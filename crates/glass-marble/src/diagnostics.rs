//! Redacted diagnostic journals for the self-hosted host and its phones.
//!
//! These logs are debugging data, not analytics: they stay in the operator's
//! data directory, are written owner-only, and every value passes through the
//! shared redaction layer before serialization.

use serde_json::{Value, json};
use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, OnceLock};

const HOST_LOG: &str = "host.jsonl";
const MAX_LOG_BYTES: u64 = 16 * 1024 * 1024;
const LOG_BACKUPS: usize = 4;

struct DiagnosticStore {
    dir: PathBuf,
}

fn slot() -> &'static Mutex<Option<DiagnosticStore>> {
    static STORE: OnceLock<Mutex<Option<DiagnosticStore>>> = OnceLock::new();
    STORE.get_or_init(|| Mutex::new(None))
}

fn unix_millis() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|elapsed| elapsed.as_millis() as u64)
        .unwrap_or_default()
}

/// Configure the process-wide diagnostic directory. Marble is single-instance
/// per data directory, so one process-wide journal is the correct scope.
pub fn configure(data_dir: &Path) {
    let dir = data_dir.join("diagnostics");
    if let Err(error) = fs::create_dir_all(&dir) {
        tracing::warn!(%error, dir = %dir.display(), "diagnostic logging is unavailable");
        return;
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        if let Ok(metadata) = fs::metadata(&dir) {
            let mut permissions = metadata.permissions();
            permissions.set_mode(0o700);
            let _ = fs::set_permissions(&dir, permissions);
        }
    }
    *slot().lock().unwrap_or_else(|error| error.into_inner()) = Some(DiagnosticStore { dir });
}

fn rotate_if_needed(path: &Path, incoming: usize) -> std::io::Result<()> {
    let len = fs::metadata(path)
        .map(|metadata| metadata.len())
        .unwrap_or(0);
    if len + incoming as u64 <= MAX_LOG_BYTES {
        return Ok(());
    }
    let oldest = path.with_file_name(format!("{}.{LOG_BACKUPS}", file_name(path)));
    let _ = fs::remove_file(oldest);
    for index in (1..LOG_BACKUPS).rev() {
        let from = path.with_file_name(format!("{}.{index}", file_name(path)));
        let to = path.with_file_name(format!("{}.{}", file_name(path), index + 1));
        if from.exists() {
            fs::rename(&from, &to)?;
        }
    }
    if path.exists() {
        fs::rename(path, path.with_file_name(format!("{}.1", file_name(path))))?;
    }
    Ok(())
}

fn file_name(path: &Path) -> String {
    path.file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_else(|| "diagnostics.jsonl".into())
}

fn append_jsonl_batch(path: &Path, values: &[Value]) -> std::io::Result<()> {
    static WRITE_LOCK: OnceLock<Mutex<()>> = OnceLock::new();
    let mut bytes = Vec::new();
    for value in values {
        serde_json::to_writer(&mut bytes, value)?;
        bytes.push(b'\n');
    }
    let _write = WRITE_LOCK
        .get_or_init(|| Mutex::new(()))
        .lock()
        .unwrap_or_else(|error| error.into_inner());
    rotate_if_needed(path, bytes.len())?;
    let mut options = fs::OpenOptions::new();
    options.create(true).append(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600).custom_flags(libc::O_NOFOLLOW);
    }
    let mut file = options.open(path)?;
    file.write_all(&bytes)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mut permissions = file.metadata()?.permissions();
        permissions.set_mode(0o600);
        let _ = file.set_permissions(permissions);
    }
    Ok(())
}

fn append_jsonl(path: &Path, value: &Value) -> std::io::Result<()> {
    append_jsonl_batch(path, std::slice::from_ref(value))
}

/// Append one redacted host diagnostic event. Logging must never break the
/// product path it describes, so I/O failure is only traced.
pub fn log(event: &str, fields: Value) {
    let record = json!({
        "kind": event,
        "timestampUnixMs": unix_millis(),
        "component": "host",
        "fields": glass_redaction::redact_value(&fields),
    });
    let path = {
        let guard = slot().lock().unwrap_or_else(|error| error.into_inner());
        guard.as_ref().map(|store| store.dir.join(HOST_LOG))
    };
    if let Some(path) = path
        && let Err(error) = append_jsonl(&path, &record)
    {
        tracing::warn!(%error, path = %path.display(), "could not write a host diagnostic");
    }
}

fn safe_device_id(device_id: &str) -> String {
    let filtered: String = device_id
        .chars()
        .filter(|character| character.is_ascii_alphanumeric() || matches!(character, '-' | '_'))
        .take(96)
        .collect();
    if filtered.is_empty() {
        "unknown-device".into()
    } else {
        filtered
    }
}

/// Store one batch of phone diagnostics beside the host logs. The phone's own
/// timestamps stay in each record; `hostReceivedUnixMs` records when the host
/// accepted them.
pub fn append_ios(device_id: &str, records: &[Value]) -> Result<usize, String> {
    let path = {
        let guard = slot().lock().unwrap_or_else(|error| error.into_inner());
        guard.as_ref().map(|store| {
            store
                .dir
                .join(format!("ios-{}.jsonl", safe_device_id(device_id)))
        })
    }
    .ok_or_else(|| "diagnostic logging is not configured".to_owned())?;
    let device_id = safe_device_id(device_id);
    let values = records
        .iter()
        .take(512)
        .map(|record| {
            json!({
                "kind": "ios_diagnostic",
                "component": "ios",
                "hostReceivedUnixMs": unix_millis(),
                "deviceId": device_id,
                "record": glass_redaction::redact_value(record),
            })
        })
        .collect::<Vec<_>>();
    let accepted = values.len();
    append_jsonl_batch(&path, &values).map_err(|error| error.to_string())?;
    Ok(accepted)
}

/// Expose the configured directory for product surfaces that need to tell the
/// operator where the private journals live.
pub fn directory() -> Option<PathBuf> {
    slot()
        .lock()
        .unwrap_or_else(|error| error.into_inner())
        .as_ref()
        .map(|store| store.dir.clone())
}
