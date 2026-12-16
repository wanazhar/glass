//! Encrypted credential vault and its narrow broker.
//!
//! The vault is host-only storage: keys and sealed records live under Marble's
//! data directory with owner-only permissions, outside every conversation
//! workspace. MCP bridges never see vault keys; they present a scoped,
//! expiring ticket to the broker and receive exactly the credential bytes
//! their connector configuration was authorized to use. Tickets and secret
//! values are never written to the transcript, tool output, or logs. In the
//! confined posture Core's sandbox read allowlist keeps them out of reach of
//! a hijacked shell; in the default shared-host posture the same guarantee
//! comes from the action-level command gate, which refuses reads of this
//! directory, and from exact-value redaction: every key, credential and
//! ticket the vault handles is registered with glass-redaction on use, so
//! even output that captures bytes cannot carry them into any surface.

use base64::Engine;
use ring::aead::{Aad, LessSafeKey, Nonce, UnboundKey};
use ring::rand::{SecureRandom, SystemRandom};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::HashMap;
use std::io::{BufRead, BufReader, Write};
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

const KEY_FILE: &str = "vault.key";
const RECORD_DIR: &str = "credentials";
const SOCKET_FILE: &str = "broker.sock";

fn now_millis() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|elapsed| elapsed.as_millis() as u64)
        .unwrap_or_default()
}

fn random_bytes(size: usize) -> Result<Vec<u8>, String> {
    let mut bytes = vec![0; size];
    SystemRandom::new()
        .fill(&mut bytes)
        .map_err(|_| "secure randomness is unavailable".to_string())?;
    Ok(bytes)
}

fn random_token() -> Result<String, String> {
    Ok(random_bytes(24)?
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect())
}

/// Register secret bytes with the process-wide exact redaction in every form
/// a shell could print them: the raw bytes as lossy text (a plain `cat`), the
/// hex encoding (`xxd`, `od`), and base64 (`base64`). Redaction is a backstop
/// behind the command gate — a value that never prints plainly still never
/// reaches a log or transcript in any of those shapes.
fn register_secret_material(bytes: &[u8]) {
    glass_redaction::register_exact_secret(&String::from_utf8_lossy(bytes));
    glass_redaction::register_exact_secret(
        &bytes
            .iter()
            .map(|byte| format!("{byte:02x}"))
            .collect::<String>(),
    );
    glass_redaction::register_exact_secret(
        &base64::engine::general_purpose::STANDARD.encode(bytes),
    );
}

pub(crate) fn write_private(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt};
    use std::sync::atomic::{AtomicU64, Ordering};
    let Some(parent) = path.parent() else {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            "private write path has no parent directory",
        ));
    };
    std::fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(parent)?;
    static SEQUENCE: AtomicU64 = AtomicU64::new(0);
    let sequence = SEQUENCE.fetch_add(1, Ordering::Relaxed);
    let name = path
        .file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_else(|| "private".into());
    let temporary = parent.join(format!("{name}.{}-{sequence}.tmp", std::process::id()));
    let write = (|| {
        let mut file = std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(&temporary)?;
        file.write_all(bytes)?;
        file.sync_all()
    })();
    if let Err(error) = write {
        let _ = std::fs::remove_file(&temporary);
        return Err(error);
    }
    if let Err(error) = std::fs::rename(&temporary, path) {
        let _ = std::fs::remove_file(&temporary);
        return Err(error);
    }
    if let Ok(directory) = std::fs::File::open(parent) {
        let _ = directory.sync_all();
    }
    Ok(())
}

/// AEAD vault rooted in one host-private directory.
pub struct Vault {
    root: PathBuf,
    key: LessSafeKey,
}

#[derive(Serialize, Deserialize)]
struct SealedRecord {
    version: u8,
    nonce: String,
    ciphertext: String,
}

impl Vault {
    pub fn open(root: &Path) -> Result<Self, String> {
        use std::os::unix::fs::DirBuilderExt;
        std::fs::DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(root)
            .map_err(|error| error.to_string())?;
        let key_path = root.join(KEY_FILE);
        let key_bytes = match std::fs::read(&key_path) {
            Ok(bytes) if bytes.len() == 32 => bytes,
            Ok(_) => return Err("the credential vault key is damaged".into()),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                let bytes = random_bytes(32)?;
                write_private(&key_path, &bytes).map_err(|error| error.to_string())?;
                bytes
            }
            Err(error) => return Err(error.to_string()),
        };
        let key = UnboundKey::new(&ring::aead::AES_256_GCM, &key_bytes)
            .map_err(|_| "the credential vault key is invalid".to_string())?;
        register_secret_material(&key_bytes);
        Ok(Self {
            root: root.to_path_buf(),
            key: LessSafeKey::new(key),
        })
    }

    /// The host-private root the vault key, records and broker sockets live in.
    pub fn root(&self) -> &Path {
        &self.root
    }

    fn record_path(&self, id: &str) -> Result<PathBuf, String> {
        if id.is_empty()
            || id.len() > 128
            || !id
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_'))
        {
            return Err("invalid credential id".into());
        }
        Ok(self.root.join(RECORD_DIR).join(format!("{id}.json")))
    }

    pub fn put(&self, id: &str, secret: &[u8]) -> Result<(), String> {
        if secret.is_empty() || secret.len() > 64 * 1024 {
            return Err("a credential is nonempty and at most 64 KiB".into());
        }
        register_secret_material(secret);
        let nonce = random_bytes(12)?;
        let mut sealed = secret.to_vec();
        self.key
            .seal_in_place_append_tag(
                Nonce::assume_unique_for_key(
                    <[u8; 12]>::try_from(nonce.as_slice()).map_err(|_| "bad nonce")?,
                ),
                Aad::from(id.as_bytes()),
                &mut sealed,
            )
            .map_err(|_| "could not encrypt credential".to_string())?;
        let record = SealedRecord {
            version: 1,
            nonce: base64::engine::general_purpose::STANDARD.encode(nonce),
            ciphertext: base64::engine::general_purpose::STANDARD.encode(sealed),
        };
        let encoded = serde_json::to_vec(&record).map_err(|error| error.to_string())?;
        write_private(&self.record_path(id)?, &encoded).map_err(|error| error.to_string())
    }

    pub fn get(&self, id: &str) -> Result<Vec<u8>, String> {
        let encoded = std::fs::read(self.record_path(id)?).map_err(|error| error.to_string())?;
        let record: SealedRecord = serde_json::from_slice(&encoded)
            .map_err(|_| "credential record is damaged".to_string())?;
        if record.version != 1 {
            return Err("credential record version is unsupported".into());
        }
        let nonce = base64::engine::general_purpose::STANDARD
            .decode(record.nonce)
            .map_err(|_| "credential nonce is damaged".to_string())?;
        if nonce.len() != 12 {
            return Err("credential nonce is damaged".into());
        }
        let mut ciphertext = base64::engine::general_purpose::STANDARD
            .decode(record.ciphertext)
            .map_err(|_| "credential bytes are damaged".to_string())?;
        let opened = self
            .key
            .open_in_place(
                Nonce::assume_unique_for_key(
                    <[u8; 12]>::try_from(nonce.as_slice()).map_err(|_| "bad nonce")?,
                ),
                Aad::from(id.as_bytes()),
                &mut ciphertext,
            )
            .map_err(|_| "credential authentication failed".to_string())?;
        register_secret_material(opened);
        Ok(opened.to_vec())
    }

    pub fn delete(&self, id: &str) -> Result<(), String> {
        match std::fs::remove_file(self.record_path(id)?) {
            Ok(()) => Ok(()),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
            Err(error) => Err(error.to_string()),
        }
    }
}

struct Ticket {
    credential_ids: Vec<String>,
    expires_at: u64,
    uses: u32,
    /// Per-credential expiry captured at issuance: the broker refuses to
    /// serve one credential past its own expiry while the ticket — and the
    /// healthier credentials sharing it — stays valid.
    credential_expiry: HashMap<String, u64>,
}

/// Scoped ticket broker listening only on a host-private Unix socket.
pub struct VaultBroker {
    socket: PathBuf,
    tickets: Arc<Mutex<HashMap<String, Ticket>>>,
}

impl VaultBroker {
    pub fn start(vault: Arc<Vault>) -> Result<Self, String> {
        let socket = vault.root.join(SOCKET_FILE);
        if let Some(parent) = socket.parent() {
            std::fs::create_dir_all(parent).map_err(|error| error.to_string())?;
        }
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
            .name("glass-marble-vault-broker".into())
            .spawn(move || {
                for stream in listener.incoming() {
                    let Ok(stream) = stream else {
                        continue;
                    };
                    let vault = Arc::clone(&vault);
                    let tickets = Arc::clone(&tickets);
                    std::thread::spawn(move || handle_client(stream, vault, tickets));
                }
            })
            .map_err(|error| error.to_string())?;
        Ok(broker)
    }

    pub fn socket_path(&self) -> &Path {
        &self.socket
    }

    /// Issue one expiring ticket scoped to exact credential ids.
    pub fn issue_ticket(
        &self,
        credential_ids: Vec<String>,
        ttl: Duration,
    ) -> Result<String, String> {
        self.issue_ticket_with_expiry(credential_ids, ttl, HashMap::new())
    }

    /// Issue a ticket that additionally enforces each credential's own expiry
    /// at serve time: a shared ticket may not outlive the credentials on it,
    /// but one expired credential must not take the healthy ones down with it.
    pub fn issue_ticket_with_expiry(
        &self,
        credential_ids: Vec<String>,
        ttl: Duration,
        credential_expiry: HashMap<String, u64>,
    ) -> Result<String, String> {
        if credential_ids.is_empty() || credential_ids.len() > 16 {
            return Err("a vault ticket covers one to sixteen credentials".into());
        }
        let token = random_token()?;
        let expires_at = if ttl.is_zero() {
            0
        } else {
            now_millis().saturating_add(ttl.as_millis() as u64)
        };
        let mut tickets = self
            .tickets
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        tickets.retain(|_, ticket| ticket.expires_at == 0 || ticket.expires_at > now_millis());
        glass_redaction::register_exact_secret(&token);
        tickets.insert(
            token.clone(),
            Ticket {
                credential_ids,
                expires_at,
                uses: 0,
                credential_expiry,
            },
        );
        Ok(token)
    }
}

fn broker_response(stream: &mut UnixStream, value: Value) {
    let _ = stream.write_all(value.to_string().as_bytes());
    let _ = stream.write_all(b"\n");
}

fn brokered_credential(
    socket: &Path,
    ticket: &str,
    credential_id: &str,
) -> Result<Vec<u8>, String> {
    let mut stream =
        UnixStream::connect(socket).map_err(|_| "the vault broker is unavailable".to_string())?;
    stream
        .set_read_timeout(Some(Duration::from_secs(5)))
        .map_err(|_| "the vault broker is unavailable".to_string())?;
    stream
        .write_all(
            serde_json::json!({"ticket": ticket, "credentialId": credential_id})
                .to_string()
                .as_bytes(),
        )
        .and_then(|_| stream.write_all(b"\n"))
        .map_err(|_| "the vault broker request could not be sent".to_string())?;
    let mut reader = BufReader::new(stream);
    let mut line = String::new();
    reader
        .read_line(&mut line)
        .map_err(|_| "the vault broker reply could not be read".to_string())?;
    if line.len() > 128 * 1024 {
        return Err("the vault broker reply is too large".into());
    }
    let reply: Value = serde_json::from_str(line.trim())
        .map_err(|_| "the vault broker reply was malformed".to_string())?;
    if reply["ok"].as_bool() != Some(true) {
        return Err("the vault broker refused the credential".into());
    }
    let encoded = reply["secretBase64"]
        .as_str()
        .ok_or_else(|| "the vault broker reply was malformed".to_string())?;
    let secret = base64::engine::general_purpose::STANDARD
        .decode(encoded)
        .map_err(|_| "the vault broker reply was malformed".to_string())?;
    register_secret_material(&secret);
    Ok(secret)
}

/// Resolve exact credential ids through the broker. The ticket is scoped to
/// those ids and expires quickly; no vault key or long-lived ticket is shared
/// with the caller. Returned bytes are registered for exact redaction before
/// use.
pub(crate) fn brokered_credentials(
    broker: &VaultBroker,
    credential_ids: &[String],
    credential_expiry: HashMap<String, u64>,
) -> Result<HashMap<String, Vec<u8>>, String> {
    if credential_ids.is_empty() || credential_ids.len() > 16 {
        return Err("one vault fill resolves one to sixteen credentials".into());
    }
    let ticket = broker.issue_ticket_with_expiry(
        credential_ids.to_vec(),
        Duration::from_secs(15),
        credential_expiry,
    )?;
    let mut resolved = HashMap::new();
    for credential_id in credential_ids {
        let secret = brokered_credential(broker.socket_path(), &ticket, credential_id)?;
        resolved.insert(credential_id.clone(), secret);
    }
    Ok(resolved)
}

fn handle_client(
    mut stream: UnixStream,
    vault: Arc<Vault>,
    tickets: Arc<Mutex<HashMap<String, Ticket>>>,
) {
    let _ = stream.set_read_timeout(Some(Duration::from_secs(5)));
    let cloned = match stream.try_clone() {
        Ok(cloned) => cloned,
        Err(_) => return,
    };
    let mut reader = BufReader::new(cloned);
    let mut line = String::new();
    if reader.read_line(&mut line).is_err() || line.len() > 4096 {
        broker_response(
            &mut stream,
            serde_json::json!({"ok":false,"error":"invalid_request"}),
        );
        return;
    }
    let request: Value = match serde_json::from_str(&line) {
        Ok(request) => request,
        Err(_) => {
            broker_response(
                &mut stream,
                serde_json::json!({"ok":false,"error":"invalid_request"}),
            );
            return;
        }
    };
    let token = request["ticket"].as_str().unwrap_or_default();
    let credential = request["credentialId"].as_str().unwrap_or_default();
    let allowed = {
        let mut tickets = tickets.lock().unwrap_or_else(|error| error.into_inner());
        let now = now_millis();
        tickets.retain(|_, ticket| ticket.expires_at == 0 || ticket.expires_at > now);
        // Tickets are not use-capped: every one-shot connector invocation
        // re-resolves its references, so a cap would silently break a healthy
        // connector after enough routine calls. The boundary is instead that
        // tickets live only in memory, are scoped to exact credential ids, and
        // die with the host — while the config carrying one is owner-readable
        // only and outside every sandbox's allowlist.
        match tickets.get_mut(token) {
            Some(ticket) if ticket.credential_ids.iter().any(|id| id == credential) => {
                let credential_expired = ticket
                    .credential_expiry
                    .get(credential)
                    .is_some_and(|expires| *expires <= now);
                if credential_expired {
                    false
                } else {
                    ticket.uses += 1;
                    true
                }
            }
            _ => false,
        }
    };
    if !allowed {
        broker_response(
            &mut stream,
            serde_json::json!({"ok":false,"error":"ticket_refused"}),
        );
        return;
    }
    match vault.get(credential) {
        Ok(secret) => broker_response(
            &mut stream,
            serde_json::json!({
                "ok": true,
                "secretBase64": base64::engine::general_purpose::STANDARD.encode(secret),
            }),
        ),
        Err(_) => broker_response(
            &mut stream,
            serde_json::json!({"ok":false,"error":"credential_unavailable"}),
        ),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sealed_credentials_round_trip_and_tampering_fails() {
        let root = std::env::temp_dir().join(format!(
            "glass-marble-vault-test-{}",
            crate::next_request_id()
        ));
        let vault = Vault::open(&root).unwrap();
        vault.put("credential-one", b"secret bytes").unwrap();
        assert_eq!(vault.get("credential-one").unwrap(), b"secret bytes");
        let path = root.join("credentials/credential-one.json");
        let mut encoded: Value = serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
        let mut ciphertext = base64::engine::general_purpose::STANDARD
            .decode(encoded["ciphertext"].as_str().unwrap())
            .unwrap();
        ciphertext[0] ^= 0x01;
        encoded["ciphertext"] =
            Value::String(base64::engine::general_purpose::STANDARD.encode(ciphertext));
        std::fs::write(&path, encoded.to_string()).unwrap();
        assert!(vault.get("credential-one").is_err());
        let _ = std::fs::remove_dir_all(root);
    }

    fn broker_roundtrip(broker: &VaultBroker, ticket: &str, credential: &str) -> Value {
        use std::io::Write;
        let mut stream = UnixStream::connect(broker.socket_path()).unwrap();
        stream
            .write_all(
                serde_json::json!({"ticket": ticket, "credentialId": credential})
                    .to_string()
                    .as_bytes(),
            )
            .unwrap();
        stream.write_all(b"\n").unwrap();
        let mut reply = String::new();
        let mut buffer = [0u8; 8192];
        loop {
            match std::io::Read::read(&mut stream, &mut buffer) {
                Ok(0) => break,
                Ok(read) => reply.push_str(&String::from_utf8_lossy(&buffer[..read])),
                Err(_) => break,
            }
            if reply.contains('\n') {
                break;
            }
        }
        serde_json::from_str(reply.trim()).unwrap()
    }

    #[test]
    fn broker_serves_only_the_scoped_credential_to_a_valid_ticket() {
        let root = std::env::temp_dir().join(format!(
            "glass-marble-broker-test-{}",
            crate::next_request_id()
        ));
        let vault = Arc::new(Vault::open(&root).unwrap());
        vault.put("credential-one", b"first secret").unwrap();
        vault.put("credential-two", b"second secret").unwrap();
        let broker = VaultBroker::start(Arc::clone(&vault)).unwrap();
        let ticket = broker
            .issue_ticket(vec!["credential-one".into()], Duration::ZERO)
            .unwrap();

        let reply = broker_roundtrip(&broker, &ticket, "credential-one");
        assert_eq!(reply["ok"], true);
        let bytes = base64::engine::general_purpose::STANDARD
            .decode(reply["secretBase64"].as_str().unwrap())
            .unwrap();
        assert_eq!(bytes, b"first secret");

        // The same ticket is refused for a credential outside its scope and
        // an unknown ticket is refused outright.
        let reply = broker_roundtrip(&broker, &ticket, "credential-two");
        assert_ne!(reply["ok"], true, "cross-scope disclosure is refused");
        let reply = broker_roundtrip(&broker, "not-a-ticket", "credential-one");
        assert_ne!(reply["ok"], true, "an unknown ticket is refused");
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn a_ticket_refuses_only_the_credential_that_expired() {
        let root = std::env::temp_dir().join(format!(
            "glass-marble-broker-expiry-{}",
            crate::next_request_id()
        ));
        let vault = Arc::new(Vault::open(&root).unwrap());
        vault.put("credential-expired", b"stale secret").unwrap();
        vault.put("credential-healthy", b"live secret").unwrap();
        let broker = VaultBroker::start(Arc::clone(&vault)).unwrap();
        let mut expiry = HashMap::new();
        expiry.insert("credential-expired".to_string(), now_millis() - 1);
        let ticket = broker
            .issue_ticket_with_expiry(
                vec!["credential-expired".into(), "credential-healthy".into()],
                Duration::ZERO,
                expiry,
            )
            .unwrap();

        // The expired credential is refused even though the ticket itself is
        // valid and never-expiring…
        let reply = broker_roundtrip(&broker, &ticket, "credential-expired");
        assert_ne!(
            reply["ok"], true,
            "an expired credential is refused at serve time"
        );
        // …and the healthy credential sharing the same ticket is unaffected.
        let reply = broker_roundtrip(&broker, &ticket, "credential-healthy");
        assert_eq!(
            reply["ok"], true,
            "one expiry never takes healthy credentials down with it"
        );
        let bytes = base64::engine::general_purpose::STANDARD
            .decode(reply["secretBase64"].as_str().unwrap())
            .unwrap();
        assert_eq!(bytes, b"live secret");

        // A credential whose expiry is still in the future is served.
        let mut expiry = HashMap::new();
        expiry.insert("credential-healthy".to_string(), now_millis() + 60_000);
        let ticket = broker
            .issue_ticket_with_expiry(vec!["credential-healthy".into()], Duration::ZERO, expiry)
            .unwrap();
        let reply = broker_roundtrip(&broker, &ticket, "credential-healthy");
        assert_eq!(reply["ok"], true, "a future expiry does not refuse service");
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn vault_records_are_owner_readable_only() {
        use std::os::unix::fs::PermissionsExt;
        let root = std::env::temp_dir().join(format!(
            "glass-marble-vault-mode-{}",
            crate::next_request_id()
        ));
        let vault = Vault::open(&root).unwrap();
        vault.put("credential-one", b"secret").unwrap();
        for path in [
            root.join("vault.key"),
            root.join("credentials/credential-one.json"),
        ] {
            let mode = std::fs::metadata(&path).unwrap().permissions().mode() & 0o777;
            assert_eq!(mode, 0o600, "{} is host-private", path.display());
        }
        let _ = std::fs::remove_dir_all(root);
    }
}
