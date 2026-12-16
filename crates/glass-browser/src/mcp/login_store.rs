//! Saved-login persistence for `browser_logins`.
//!
//! Two explicit modes, chosen by environment at spawn time:
//!
//! - **Brokered** (`GLASS_LOGIN_BROKER_SOCKET` + `GLASS_LOGIN_BROKER_TICKET`):
//!   Marble-managed browsers persist logins through the host's ticketed Unix
//!   broker into the AEAD vault. The browser process handles cookies and
//!   localStorage only transiently to capture or restore them; nothing secret
//!   is ever written to a file, logged, or returned in tool output.
//! - **Files** (neither variable set): standalone glass-browser keeps the
//!   historical per-file store under the config dir. Marble-managed lanes are
//!   always spawned brokered, so the file path is unreachable for them.
//!
//! In brokered mode a pre-existing plaintext login file is migrated into the
//! vault on first use and then removed; a file the broker refuses is removed
//! anyway, so secret cookies/localStorage are never left behind in plaintext.

use serde_json::{Value, json};
use std::io::{BufRead, BufReader, Write};
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::time::Duration;

const MAX_REPLY_BYTES: u64 = 96 * 1024;

enum LoginStore {
    Brokered { socket: PathBuf, ticket: String },
    Files,
}

fn store() -> LoginStore {
    match (
        std::env::var_os("GLASS_LOGIN_BROKER_SOCKET"),
        std::env::var_os("GLASS_LOGIN_BROKER_TICKET"),
    ) {
        (Some(socket), Some(ticket)) => {
            let ticket = ticket.to_string_lossy().into_owned();
            // The ticket sits in this process's environment; nothing that
            // ever prints may carry it.
            super::secrets::register_exact_redactions(vec![ticket.clone()]);
            LoginStore::Brokered {
                socket: PathBuf::from(socket),
                ticket,
            }
        }
        // A socket without a ticket (or the reverse) is a misconfigured
        // Marble spawn; failing closed into file mode would silently write
        // plaintext, so the brokered half alone still means brokered — and
        // every op errors on the missing half instead.
        (Some(socket), None) => LoginStore::Brokered {
            socket: PathBuf::from(socket),
            ticket: String::new(),
        },
        (None, Some(_)) => LoginStore::Brokered {
            socket: PathBuf::new(),
            ticket: String::new(),
        },
        (None, None) => LoginStore::Files,
    }
}

/// Whether this process persists logins through the host broker.
pub(crate) fn brokered() -> bool {
    matches!(store(), LoginStore::Brokered { .. })
}

fn broker_call(socket: &Path, ticket: &str, request: Value) -> Result<Value, String> {
    if ticket.is_empty() || socket.as_os_str().is_empty() {
        return Err("the login broker is not configured".into());
    }
    let mut stream =
        UnixStream::connect(socket).map_err(|_| "the login broker is unavailable".to_string())?;
    stream
        .set_read_timeout(Some(Duration::from_secs(10)))
        .and_then(|_| stream.set_write_timeout(Some(Duration::from_secs(10))))
        .map_err(|_| "the login broker is unavailable".to_string())?;
    let mut framed = request;
    framed["ticket"] = json!(ticket);
    stream
        .write_all(framed.to_string().as_bytes())
        .and_then(|_| stream.write_all(b"\n"))
        .map_err(|_| "the login broker request could not be sent".to_string())?;
    let mut reader = BufReader::new(stream);
    let mut line = String::new();
    {
        let mut limited = std::io::Read::take(&mut reader, MAX_REPLY_BYTES + 1);
        BufRead::read_line(&mut limited, &mut line)
            .map_err(|_| "the login broker reply could not be read".to_string())?;
    }
    if line.len() as u64 > MAX_REPLY_BYTES {
        return Err("the login broker reply is too large".into());
    }
    serde_json::from_str(line.trim())
        .map_err(|_| "the login broker reply was malformed".to_string())
}

fn broker_error(reply: &Value, fallback: &str) -> String {
    match reply["error"].as_str() {
        Some("no_such_login") => "no_such_login".into(),
        Some("invalid_name") => "invalid_name".into(),
        Some("invalid_payload") => "the login broker refused the payload".into(),
        Some("too_many_logins") => "the login store is full".into(),
        _ => fallback.into(),
    }
}

/// Register a payload's cookie and storage values with the process-wide
/// redaction registry: the bytes are transient here, but nothing that ever
/// prints may carry them.
fn register_payload_secrets(payload: &Value) {
    let mut values = Vec::new();
    if let Some(cookies) = payload["cookies"].as_array() {
        for cookie in cookies {
            if let Some(value) = cookie["value"].as_str() {
                values.push(value.to_owned());
            }
        }
    }
    if let Some(storage) = payload["storage"].as_object() {
        for value in storage.values() {
            if let Some(value) = value.as_str() {
                values.push(value.to_owned());
            }
        }
    }
    super::secrets::register_exact_redactions(values);
}

// ---- brokered operations ----

fn brokered_save(socket: &Path, ticket: &str, name: &str, payload: &Value) -> Result<(), String> {
    let reply = broker_call(
        socket,
        ticket,
        json!({"op": "save", "name": name, "payload": payload}),
    )?;
    if reply["ok"] == true {
        return Ok(());
    }
    Err(broker_error(&reply, "the login broker refused the save"))
}

fn brokered_read(socket: &Path, ticket: &str, name: &str) -> Result<Value, String> {
    let reply = broker_call(socket, ticket, json!({"op": "load", "name": name}))?;
    if reply["ok"] == true {
        let payload = reply["payload"].clone();
        register_payload_secrets(&payload);
        return Ok(payload);
    }
    Err(broker_error(&reply, "the login broker refused the load"))
}

fn brokered_list(socket: &Path, ticket: &str) -> Result<Vec<(String, String)>, String> {
    let reply = broker_call(socket, ticket, json!({"op": "list"}))?;
    if reply["ok"] != true {
        return Err(broker_error(&reply, "the login broker refused the list"));
    }
    let mut logins: Vec<(String, String)> = reply["logins"]
        .as_array()
        .map(|entries| {
            entries
                .iter()
                .filter_map(|entry| {
                    Some((
                        entry["name"].as_str()?.to_owned(),
                        entry["origin"].as_str()?.to_owned(),
                    ))
                })
                .collect()
        })
        .unwrap_or_default();
    logins.sort();
    Ok(logins)
}

fn brokered_delete(socket: &Path, ticket: &str, name: &str) -> Result<(), String> {
    let reply = broker_call(socket, ticket, json!({"op": "delete", "name": name}))?;
    if reply["ok"] == true {
        return Ok(());
    }
    Err(broker_error(&reply, "the login broker refused the delete"))
}

/// Migrate plaintext per-file logins into the broker, then remove them. A
/// file the broker definitively refuses is removed unmigrated: in a
/// Marble-managed browser plaintext login files must not survive either way.
/// Connection failures keep the files in place so a later op can retry.
fn migrate_legacy_logins(socket: &Path, ticket: &str) -> Result<(), String> {
    migrate_legacy_logins_in(&super::agent_tools::logins_dir(), socket, ticket)
}

/// Best-effort migration at server startup: plaintext login files in a
/// Marble-managed browser should not wait for the first `browser_logins`
/// call to leave the disk. Failure only defers migration to the first use.
pub(crate) fn migrate_legacy_logins_at_startup() {
    let LoginStore::Brokered { socket, ticket } = store() else {
        return;
    };
    if let Err(error) = migrate_legacy_logins(&socket, &ticket) {
        tracing::warn!("login migration deferred: {error}");
    }
}

fn migrate_legacy_logins_in(dir: &Path, socket: &Path, ticket: &str) -> Result<(), String> {
    let entries: Vec<PathBuf> = std::fs::read_dir(dir)
        .into_iter()
        .flatten()
        .flatten()
        .map(|entry| entry.path())
        .filter(|path| path.extension().is_some_and(|ext| ext == "json"))
        .collect();
    for path in entries {
        let Some(name) = path
            .file_stem()
            .map(|stem| stem.to_string_lossy().into_owned())
        else {
            continue;
        };
        let parsed = std::fs::read_to_string(&path)
            .ok()
            .and_then(|text| serde_json::from_str::<Value>(&text).ok());
        let outcome =
            parsed.filter(|payload| payload["origin"].is_string() && payload["cookies"].is_array());
        match outcome {
            Some(payload) => match brokered_save(socket, ticket, &name, &payload) {
                Ok(()) => {
                    let _ = std::fs::remove_file(&path);
                }
                Err(error) if error == "the login broker is unavailable" => {
                    return Err(error);
                }
                // Validation refusals are permanent: the file can never be
                // migrated, so it must not stay behind in plaintext either.
                Err(_) => {
                    let _ = std::fs::remove_file(&path);
                }
            },
            None => {
                let _ = std::fs::remove_file(&path);
            }
        }
    }
    Ok(())
}

fn with_brokered<T>(op: impl FnOnce(&Path, &str) -> Result<T, String>) -> Result<T, String> {
    let LoginStore::Brokered { socket, ticket } = store() else {
        unreachable!("with_brokered only runs in brokered mode");
    };
    migrate_legacy_logins(&socket, &ticket)?;
    op(&socket, &ticket)
}

// ---- public surface used by agent_tools, mirroring the file-mode API ----

pub(crate) fn save_login(name: &str, payload: &Value) -> Result<(), String> {
    register_payload_secrets(payload);
    with_brokered(|socket, ticket| brokered_save(socket, ticket, name, payload))
}

pub(crate) fn read_login(name: &str) -> Result<Value, String> {
    with_brokered(|socket, ticket| brokered_read(socket, ticket, name))
}

pub(crate) fn list_logins() -> Result<Vec<(String, String)>, String> {
    with_brokered(brokered_list)
}

pub(crate) fn delete_login(name: &str) -> Result<(), String> {
    with_brokered(|socket, ticket| brokered_delete(socket, ticket, name))
}

/// Map a broker error onto the user-facing text the file mode produces, so
/// model-facing outcomes stay identical across both persistence modes.
pub(crate) fn face_error(error: &str, name: &str) -> String {
    match error {
        "no_such_login" => format!("browser_logins: no saved login named \"{name}\"."),
        "invalid_name" => format!(
            "browser_logins name `{name}` must be 1-64 letters, digits, '.', '_' or '-', not starting with '.'."
        ),
        other => format!("browser_logins: {other}"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashMap;
    use std::os::unix::net::UnixListener;

    /// In-memory fake of the host broker implementing exactly the ops the
    /// client uses, with the same refusal shapes.
    struct FakeBroker {
        socket: PathBuf,
    }

    impl FakeBroker {
        fn start() -> Self {
            let dir = std::env::temp_dir().join(format!(
                "glass-browser-login-store-test-{}-{}",
                std::process::id(),
                std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .unwrap()
                    .as_nanos()
            ));
            std::fs::create_dir_all(&dir).unwrap();
            let socket = dir.join("broker.sock");
            let listener = UnixListener::bind(&socket).unwrap();
            let logins: std::sync::Arc<std::sync::Mutex<HashMap<String, Value>>> =
                std::sync::Arc::new(std::sync::Mutex::new(HashMap::new()));
            let serve = std::sync::Arc::clone(&logins);
            std::thread::spawn(move || {
                for stream in listener.incoming() {
                    let Ok(mut stream) = stream else { continue };
                    let cloned = stream.try_clone().unwrap();
                    let mut reader = BufReader::new(cloned);
                    let mut line = String::new();
                    if reader.read_line(&mut line).is_err() {
                        continue;
                    }
                    let request: Value = match serde_json::from_str(line.trim()) {
                        Ok(request) => request,
                        Err(_) => continue,
                    };
                    let reply = if request["ticket"].as_str() != Some("ticket") {
                        json!({"ok": false, "error": "ticket_refused"})
                    } else {
                        match request["op"].as_str().unwrap_or_default() {
                            "save" => {
                                let valid = request["payload"]["origin"]
                                    .as_str()
                                    .is_some_and(|origin| origin.starts_with("http"));
                                if valid {
                                    serve.lock().unwrap().insert(
                                        request["name"].as_str().unwrap_or_default().to_owned(),
                                        request["payload"].clone(),
                                    );
                                    json!({"ok": true})
                                } else {
                                    json!({"ok": false, "error": "invalid_payload"})
                                }
                            }
                            "load" => {
                                match serve
                                    .lock()
                                    .unwrap()
                                    .get(request["name"].as_str().unwrap_or_default())
                                {
                                    Some(payload) => json!({"ok": true, "payload": payload}),
                                    None => json!({"ok": false, "error": "no_such_login"}),
                                }
                            }
                            "list" => {
                                let logins: Vec<Value> = serve
                                    .lock()
                                    .unwrap()
                                    .iter()
                                    .map(|(name, payload)| {
                                        json!({"name": name, "origin": payload["origin"]})
                                    })
                                    .collect();
                                json!({"ok": true, "logins": logins})
                            }
                            "delete" => {
                                if serve
                                    .lock()
                                    .unwrap()
                                    .remove(request["name"].as_str().unwrap_or_default())
                                    .is_some()
                                {
                                    json!({"ok": true})
                                } else {
                                    json!({"ok": false, "error": "no_such_login"})
                                }
                            }
                            _ => json!({"ok": false, "error": "invalid_request"}),
                        }
                    };
                    let _ = stream.write_all(reply.to_string().as_bytes());
                    let _ = stream.write_all(b"\n");
                }
            });
            Self { socket }
        }
    }

    fn payload(origin: &str) -> Value {
        json!({
            "url": format!("{origin}/home"),
            "origin": origin,
            "cookies": [{"name":"sid","value":"cookie-secret"}],
            "storage": {"token":"storage-secret"}
        })
    }

    #[test]
    fn brokered_roundtrip_save_read_list_delete() {
        let broker = FakeBroker::start();
        let socket = broker.socket.as_path();
        brokered_save(socket, "ticket", "work", &payload("https://example.com")).unwrap();
        let loaded = brokered_read(socket, "ticket", "work").unwrap();
        assert_eq!(loaded["cookies"][0]["value"], "cookie-secret");
        let list = brokered_list(socket, "ticket").unwrap();
        assert_eq!(list, [("work".into(), "https://example.com".into())]);
        brokered_delete(socket, "ticket", "work").unwrap();
        assert_eq!(
            brokered_read(socket, "ticket", "work").unwrap_err(),
            "no_such_login"
        );
        // a wrong ticket is refused at every step
        assert!(brokered_read(socket, "wrong", "work").is_err());
        assert!(brokered_list(socket, "wrong").is_err());
        let _ = std::fs::remove_dir_all(socket.parent().unwrap());
    }

    #[test]
    fn migration_imports_valid_files_and_removes_every_plaintext_file() {
        let broker = FakeBroker::start();
        let dir = std::env::temp_dir().join(format!(
            "glass-browser-login-migration-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(
            dir.join("work.json"),
            payload("https://example.com").to_string(),
        )
        .unwrap();
        std::fs::write(dir.join("corrupt.json"), "{not json").unwrap();
        std::fs::write(
            dir.join("foreign.json"),
            json!({"origin":"file:///etc/passwd","cookies":[]}).to_string(),
        )
        .unwrap();

        migrate_legacy_logins_in(&dir, &broker.socket, "ticket").unwrap();

        // the valid login migrated; every plaintext file is gone either way
        assert_eq!(
            brokered_read(&broker.socket, "ticket", "work").unwrap()["storage"]["token"],
            "storage-secret"
        );
        assert!(brokered_read(&broker.socket, "ticket", "corrupt").is_err());
        assert!(brokered_read(&broker.socket, "ticket", "foreign").is_err());
        let remaining: Vec<_> = std::fs::read_dir(&dir).unwrap().collect();
        assert!(remaining.is_empty(), "no plaintext login files survive");
        let _ = std::fs::remove_dir_all(&dir);
        let _ = std::fs::remove_dir_all(broker.socket.parent().unwrap());
    }

    #[test]
    fn broker_errors_map_to_stable_user_text() {
        assert_eq!(
            face_error("no_such_login", "work"),
            "browser_logins: no saved login named \"work\"."
        );
        assert!(face_error("invalid_name", "../etc").contains("must be 1-64"));
        assert!(face_error("the login broker is unavailable", "work").contains("unavailable"));
    }

    #[test]
    fn file_mode_is_the_default_without_broker_env() {
        // The test process never carries the broker variables.
        assert!(!brokered());
    }
}
