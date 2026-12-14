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
    scrub_existing(&dir);
    *slot().lock().unwrap_or_else(|error| error.into_inner()) = Some(DiagnosticStore { dir });
}

fn rotate_if_needed(path: &Path, incoming: usize) -> std::io::Result<()> {
    glass_redaction::rotate_jsonl_journal_file(path, incoming, MAX_LOG_BYTES, LOG_BACKUPS)
}

fn rotated_journal_path(path: &Path, index: usize) -> PathBuf {
    let mut name = path
        .file_name()
        .map(std::ffi::OsString::from)
        .unwrap_or_else(|| std::ffi::OsString::from("diagnostics.jsonl"));
    if index > 0 {
        name.push(format!(".{index}"));
    }
    path.with_file_name(name)
}

fn scrub_journal_family(path: &Path) -> bool {
    let mut complete = true;
    for index in 0..=LOG_BACKUPS {
        let candidate = rotated_journal_path(path, index);
        if candidate.exists()
            && glass_redaction::scrub_jsonl_journal_file(&candidate, redacted_journal_line).is_err()
        {
            complete = false;
        }
    }
    complete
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
    // Rows are redacted before serialization, but a pre-fix journal may still
    // be dirty when a crashed or failed startup sweep left it behind. Never
    // let one new clean row certify those old bytes; the normal marker path
    // makes this check a cheap metadata read after the first scrub.
    let scrubbed_clean = scrub_journal_family(path);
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
    if scrubbed_clean {
        let _ = glass_redaction::mark_jsonl_journal_scrubbed(path);
    }
    Ok(())
}

fn append_jsonl(path: &Path, value: &Value) -> std::io::Result<()> {
    append_jsonl_batch(path, std::slice::from_ref(value))
}

fn redacted_journal_row(row: &Value) -> Value {
    let mut contextual = row.clone();
    if let Some(object) = contextual.as_object_mut() {
        if let Some(fields) = object.get_mut("fields") {
            *fields = redacted_fields(fields);
        }
        if let Some(record) = object.get_mut("record") {
            *record = redacted_ios_record(record);
        }
    }
    glass_redaction::redact_value(&contextual)
}

fn redacted_journal_line(line: &[u8]) -> String {
    let text = String::from_utf8_lossy(line);
    match serde_json::from_str::<Value>(&text) {
        Ok(row) if row.is_object() => redacted_journal_row(&row).to_string(),
        _ => glass_redaction::unreadable_journal_line(line),
    }
}

fn core_journal_name(name: &str) -> bool {
    if name.contains(".scrub-") || name.ends_with(".scrubbed-v1") {
        return false;
    }
    let base = name
        .rsplit_once('.')
        .filter(|(_, suffix)| {
            suffix
                .parse::<usize>()
                .is_ok_and(|index| (1..=LOG_BACKUPS).contains(&index))
        })
        .map(|(base, _)| base)
        .unwrap_or(name);
    base.ends_with(".tool-calls.jsonl")
        || base.ends_with(".model-requests.jsonl")
        || base.ends_with(".requests.jsonl")
}

/// Scrub dormant Core diagnostic journals anywhere beneath the product data
/// directory. Core normally rewrites a journal when that session appends
/// again, but sessions that are never resumed would otherwise keep pre-fix
/// typed input forever. Directory symlinks are not followed; a hard cap keeps
/// even a pathological nested data tree bounded at startup.
pub fn sweep_core_journals(data_dir: &Path) {
    const MAX_DIRECTORIES: usize = 8192;
    const MAX_DEPTH: usize = 32;
    let mut stack = vec![(data_dir.to_path_buf(), 0usize)];
    let mut directories = 0usize;
    while let Some((dir, depth)) = stack.pop() {
        if directories >= MAX_DIRECTORIES {
            tracing::warn!(dir = %data_dir.display(), "diagnostic journal sweep reached its directory limit");
            break;
        }
        directories += 1;
        let entries = match fs::read_dir(&dir) {
            Ok(entries) => entries,
            Err(error) => {
                tracing::warn!(%error, dir = %dir.display(), "could not inspect a directory for Core diagnostic journals");
                continue;
            }
        };
        for entry in entries.flatten() {
            let Ok(file_type) = entry.file_type() else {
                continue;
            };
            if file_type.is_dir() && depth < MAX_DEPTH {
                stack.push((entry.path(), depth + 1));
                continue;
            }
            if !file_type.is_file() {
                continue;
            }
            let journal = entry
                .file_name()
                .to_str()
                .map(core_journal_name)
                .unwrap_or(false);
            if journal && let Err(error) = glass_redaction::scrub_core_journal_file(&entry.path()) {
                tracing::warn!(%error, path = %entry.path().display(), "could not scrub a Core diagnostic journal");
            }
        }
    }
}

fn scrub_existing(dir: &Path) {
    let entries = match fs::read_dir(dir) {
        Ok(entries) => entries,
        Err(error) => {
            tracing::warn!(%error, dir = %dir.display(), "could not inspect existing diagnostic journals");
            return;
        }
    };
    for entry in entries.flatten() {
        let path = entry.path();
        let journal = path
            .file_name()
            .map(|name| {
                let name = name.to_string_lossy();
                name.contains(".jsonl")
                    && !name.contains(".scrub-")
                    && !name.ends_with(".scrubbed-v1")
            })
            .unwrap_or(false);
        if journal
            && let Err(error) =
                glass_redaction::scrub_jsonl_journal_file(&path, redacted_journal_line)
        {
            tracing::warn!(%error, path = %path.display(), "could not scrub an existing diagnostic journal");
        }
    }
}

fn redact_freeform_text(object: &mut serde_json::Map<String, Value>, key: &str, kind: &str) {
    let Some(value) = object.get_mut(key) else {
        return;
    };
    if value.get("redacted") == Some(&Value::Bool(true)) {
        return;
    }
    if let Some(text) = value.as_str() {
        *value = glass_redaction::redacted_text_metadata(kind, text);
    } else if !value.is_null() {
        *value = json!({"redacted": true, "kind": kind});
    }
}

fn redact_freeform_input_detail(object: &mut serde_json::Map<String, Value>, key: &str) {
    redact_freeform_text(object, key, "inputToolDetail");
}

/// Diagnostic rows sometimes carry fields derived from arguments as well as
/// the arguments themselves. Apply the input-tool privacy rule centrally so a
/// future callsite cannot accidentally journal typed text just because it
/// remembered the generic redactor.
fn redacted_fields(fields: &Value) -> Value {
    let mut contextual = fields.clone();
    if let Some(object) = contextual.as_object_mut() {
        if let Some(env) = object.get_mut("env") {
            *env = glass_redaction::redacted_environment_journal_value(env);
        }
        if let Some(path_env) = object.get_mut("pathEnv") {
            let present = path_env.as_bool().unwrap_or(!path_env.is_null());
            *path_env = Value::Bool(present);
        }
        let notification_tool = object
            .get("body")
            .and_then(Value::as_str)
            .and_then(|body| body.split_once(" needs your approval"))
            .map(|(tool, _)| tool.to_owned());
        if let Some(tool) = object
            .get("tool")
            .and_then(Value::as_str)
            .map(str::to_owned)
            .or(notification_tool)
        {
            if let Some(arguments) = object.get_mut("arguments") {
                *arguments = glass_redaction::redact_tool_arguments(&tool, arguments);
            }
            let sensitive_input = glass_redaction::is_sensitive_input_tool(&tool);
            let private_result = sensitive_input || glass_redaction::is_private_surface_tool(&tool);
            let result_is_error = object.get("result").and_then(Value::as_str).map(|text| {
                object
                    .get("isError")
                    .and_then(Value::as_bool)
                    .unwrap_or_else(|| {
                        object.get("status").and_then(Value::as_str) == Some("failed")
                            || text.starts_with("error:")
                            || text.starts_with("cancelled:")
                    })
            });
            if let Some(result) = object.get_mut("result") {
                if let Some(text) = result.as_str() {
                    *result = glass_redaction::redact_tool_result(
                        &tool,
                        text,
                        result_is_error.unwrap_or(false),
                    );
                } else if private_result && result.get("redacted") != Some(&Value::Bool(true)) {
                    let kind = if sensitive_input {
                        "inputToolResult"
                    } else {
                        "surfaceToolResult"
                    };
                    *result = json!({"redacted": true, "kind": kind});
                }
            }
            if sensitive_input {
                for key in ["body", "cardText", "detail", "note", "reason", "summary"] {
                    redact_freeform_input_detail(object, key);
                }
            }
        }
        // Instructions, replies and notification copy are user/model content even
        // when they are not tool arguments. Diagnostics keep their size and shape,
        // not the words themselves.
        for key in [
            "body",
            "instruction",
            "summary",
            "title",
            "needsYouReason",
            "text",
            "prompt",
            "answer",
            "preview",
        ] {
            redact_freeform_text(object, key, "freeformContent");
        }
    }
    glass_redaction::redact_value(&contextual)
}

/// Append one redacted host diagnostic event. Logging must never break the
/// product path it describes, so I/O failure is only traced.
pub fn log(event: &str, fields: Value) {
    let record = json!({
        "kind": event,
        "timestampUnixMs": unix_millis(),
        "component": "host",
        "fields": redacted_fields(&fields),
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

fn redacted_ios_record(record: &Value) -> Value {
    let mut contextual = record.clone();
    let local_notification = contextual["kind"].as_str() == Some("local_notification_post");
    if let Some(object) = contextual.as_object_mut()
        && let Some(fields) = object.get_mut("fields")
    {
        if local_notification && let Some(fields) = fields.as_object_mut() {
            redact_freeform_text(fields, "body", "notificationBody");
        }
        *fields = redacted_fields(fields);
    }
    redacted_fields(&contextual)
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
                "record": redacted_ios_record(record),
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn existing_journals_are_scrubbed_without_erasing_debug_shape() {
        let dir =
            std::env::temp_dir().join(format!("marble-diagnostic-scrub-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        let path = dir.join(HOST_LOG);
        fs::write(
            &path,
            concat!(
                "{\"kind\":\"tool_execution\",\"fields\":{\"tool\":\"glass.desktop.input\",\"arguments\":{\"action\":\"text\",\"text\":\"typed-secret\",\"x\":0.5},\"result\":\"could not type typed-secret\"}}\n",
                "{\"kind\":\"tool_execution\",\"fields\":{\"tool\":\"glass.browser.snapshot\",\"arguments\":{},\"result\":\"input value typed-secret\"}}\n",
                "{\"kind\":\"ios_diagnostic\",\"record\":{\"kind\":\"local_notification_post\",\"fields\":{\"body\":\"type typed-secret in Terminal\"}}}\n",
                "not-json typed-secret\n"
            ),
        )
        .unwrap();

        fs::write(
            path.with_file_name(format!("{HOST_LOG}.1")),
            "{\"kind\":\"tool_execution\",\"fields\":{\"tool\":\"glass.desktop.input\",\"arguments\":{\"action\":\"paste\",\"text\":\"backup-secret\"}}}\n",
        )
        .unwrap();

        scrub_existing(&dir);
        let scrubbed = fs::read_to_string(&path).unwrap();
        assert!(!scrubbed.contains("typed-secret"), "{scrubbed}");
        assert!(!scrubbed.contains("not-json"), "{scrubbed}");
        assert!(scrubbed.contains("\"action\":\"text\""), "{scrubbed}");
        assert!(scrubbed.contains("inputToolResult"), "{scrubbed}");
        assert!(scrubbed.contains("surfaceToolResult"), "{scrubbed}");
        assert!(scrubbed.contains("notificationBody"), "{scrubbed}");
        assert!(scrubbed.contains("unreadable_diagnostic"), "{scrubbed}");
        let backup = fs::read_to_string(path.with_file_name(format!("{HOST_LOG}.1"))).unwrap();
        assert!(!backup.contains("backup-secret"), "{backup}");
        assert!(backup.contains("\"action\":\"paste\""), "{backup}");
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn input_tool_rows_redact_arguments_results_and_derived_details() {
        let row = redacted_fields(&json!({
            "tool": "glass.desktop.input",
            "arguments": {
                "action": "text",
                "text": "person@example.com",
                "x": 0.5,
                "steps": [{"action":"key-chord","keys":["Control","a"]}],
            },
            "result": "could not type typed-secret",
            "cardText": "type typed-secret in Terminal",
            "detail": "type typed-secret in Terminal",
            "reason": "approval detail typed-secret",
        }));
        let encoded = row.to_string();
        for secret in ["typed-secret", "person@example.com", "Control"] {
            assert!(!encoded.contains(secret), "{encoded}");
        }
        assert_eq!(row["arguments"]["action"], "text");
        assert_eq!(row["arguments"]["x"], json!(0.5));
        assert!(row["arguments"]["text"]["redacted"].as_bool().unwrap());
        assert_eq!(
            row["arguments"]["text"]["lengthBytes"],
            json!("person@example.com".len())
        );
        assert!(
            row["arguments"]["steps"][0]["keys"]["redacted"]
                .as_bool()
                .unwrap()
        );
        assert_eq!(row["result"]["kind"], "inputToolResult");
        assert_eq!(row["cardText"]["kind"], "inputToolDetail");
        assert_eq!(row["detail"]["kind"], "inputToolDetail");
    }

    #[test]
    fn browser_rows_keep_targets_while_hiding_fills_clipboard_and_keys() {
        let row = redacted_fields(&json!({
            "tool": "glass.browser.fill_form",
            "arguments": {"fields":[{"target":"name=Password","value":"fill-secret"}]},
        }));
        assert_eq!(row["arguments"]["fields"][0]["target"], "name=Password");
        assert!(
            row["arguments"]["fields"][0]["value"]["redacted"]
                .as_bool()
                .unwrap()
        );
        assert!(!row.to_string().contains("fill-secret"));

        for (tool, arguments, hidden) in [
            (
                "glass.browser.clipboard",
                json!({"action":"write","text":"clipboard-secret"}),
                "clipboard-secret",
            ),
            (
                "glass.browser.press_key",
                json!({"key":"Control+Shift+Secret"}),
                "Control+Shift+Secret",
            ),
        ] {
            let row = redacted_fields(&json!({"tool": tool, "arguments": arguments}));
            assert!(!row.to_string().contains(hidden), "{row}");
        }
    }

    #[test]
    fn ios_records_apply_input_redaction_inside_the_fields_envelope() {
        let row = redacted_ios_record(&json!({
            "kind":"desktop_input",
            "fields":{
                "tool":"glass.desktop.input",
                "arguments":{"action":"text","text":"person@example.com"},
                "body":"glass.desktop.input needs your approval: type typed-secret",
            }
        }));
        assert!(!row.to_string().contains("typed-secret"), "{row}");
        assert!(!row.to_string().contains("person@example.com"), "{row}");
        assert_eq!(row["fields"]["arguments"]["action"], "text");
        assert!(
            row["fields"]["arguments"]["text"]["redacted"]
                .as_bool()
                .unwrap()
        );
        assert_eq!(
            row["fields"]["arguments"]["text"]["lengthBytes"],
            json!("person@example.com".len())
        );
    }

    #[test]
    fn approval_notification_rows_do_not_journal_input_detail() {
        let row = redacted_fields(&json!({
            "event": "approval",
            "title": "Marble needs your approval",
            "body": "glass.desktop.input needs your approval (desktop_control): type typed-secret in Terminal",
            "status": "sent",
        }));
        assert!(!row.to_string().contains("typed-secret"));
        assert!(row["body"].to_string().contains("lengthChars"));
    }

    #[test]
    fn ios_local_notification_bodies_are_metadata_even_without_tool_context() {
        let row = redacted_ios_record(&json!({
            "kind":"local_notification_post",
            "fields":{
                "type":"needs_you",
                "status":"posted",
                "title":"Marble needs you",
                "body":"type typed-secret in Terminal",
            }
        }));
        let encoded = row.to_string();
        assert!(!encoded.contains("typed-secret"), "{encoded}");
        assert_eq!(row["fields"]["type"], "needs_you");
        assert_eq!(row["fields"]["status"], "posted");
        assert_eq!(row["fields"]["body"]["kind"], "notificationBody");
        assert_eq!(
            row["fields"]["body"]["lengthChars"],
            json!("type typed-secret in Terminal".chars().count())
        );
    }

    #[test]
    fn user_and_model_copy_is_metadata_in_every_diagnostic_row() {
        let row = redacted_fields(&json!({
            "title": "Private conversation title typed-secret",
            "body": "assistant preview typed-secret",
            "instruction": "type typed-secret into the desktop",
            "summary": "I typed typed-secret",
            "needsYouReason": "type typed-secret in Terminal",
            "reason": "the routed ticket was admitted for this target",
        }));
        let encoded = row.to_string();
        assert!(!encoded.contains("typed-secret"), "{encoded}");
        for key in ["title", "body", "instruction", "summary", "needsYouReason"] {
            assert_eq!(row[key]["kind"], "freeformContent", "{key}: {row}");
            assert!(row[key]["lengthChars"].as_u64().unwrap() > 0);
        }
        assert_eq!(
            row["reason"],
            "the routed ticket was admitted for this target"
        );
    }

    #[test]
    fn input_redaction_is_idempotent_and_noninput_rows_keep_debugging_text() {
        let once = redacted_fields(&json!({
            "tool": "glass.desktop.input",
            "arguments": {"action":"text","text":"typed-secret"},
            "result": "typed-secret",
            "detail": "type typed-secret",
        }));
        let twice = redacted_fields(&once);
        assert_eq!(once, twice);
        assert!(twice.to_string().contains("lengthChars"));

        let ordinary = redacted_fields(&json!({
            "tool": "bash",
            "arguments": {"command":"printf hello"},
            "result": "hello",
            "detail": "printf hello",
        }));
        assert_eq!(ordinary["arguments"]["command"], "printf hello");
        assert_eq!(ordinary["result"], "hello");
        assert_eq!(ordinary["detail"], "printf hello");
    }

    #[test]
    fn launch_app_rows_redact_commands_but_keep_safe_approval_shape() {
        let row = redacted_fields(&json!({
            "tool": "glass.desktop.launch_app",
            "arguments": {
                "command": "sh -c 'echo typed-launch-secret'",
                "app": "Terminal",
                "timeoutMs": 5000
            },
            "result": "error: Starting installed desktop application: resource temporarily unavailable (os error 11)",
            "isError": true,
            "safeCardText": "run a command in Terminal",
        }));
        let encoded = row.to_string();
        assert!(!encoded.contains("typed-launch-secret"), "{encoded}");
        assert_eq!(row["arguments"]["app"], "Terminal");
        assert_eq!(row["arguments"]["timeoutMs"], 5000);
        assert_eq!(row["arguments"]["command"]["kind"], "command");
        assert!(row["arguments"]["command"]["redacted"].as_bool().unwrap());
        assert_eq!(
            row["result"],
            "error: Starting installed desktop application: resource temporarily unavailable (os error 11)"
        );
        assert_eq!(row["safeCardText"], "run a command in Terminal");
    }

    #[test]
    fn invalid_utf8_does_not_stop_host_journal_scrubbing() {
        let unique = format!(
            "marble-diagnostic-invalid-utf8-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        );
        let dir = std::env::temp_dir().join(unique);
        fs::create_dir_all(&dir).unwrap();
        let path = dir.join(HOST_LOG);
        let mut bytes = br#"{"kind":"tool_execution","fields":{"tool":"glass.desktop.input","arguments":{"action":"text","text":"typed-secret"},"result":"could not type typed-secret","isError":true}}"#.to_vec();
        bytes.push(b'\n');
        bytes.extend_from_slice(b"{broken-\xff typed-secret}\n");
        bytes.extend_from_slice(br#"{"kind":"tool_execution","fields":{"tool":"glass.browser.navigate","arguments":{"url":"https://example.test"},"result":"error: os error 11","isError":true}}"#);
        bytes.push(b'\n');
        fs::write(&path, bytes).unwrap();

        scrub_existing(&dir);
        let scrubbed = fs::read_to_string(&path).unwrap();
        assert!(!scrubbed.contains("typed-secret"), "{scrubbed}");
        assert!(scrubbed.contains("unreadable_diagnostic"), "{scrubbed}");
        assert!(scrubbed.contains("os error 11"), "{scrubbed}");
        assert!(!dir.join(".host.jsonl.scrubbed-v1.scrubbed-v1").exists());
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            assert_eq!(
                fs::metadata(&path).unwrap().permissions().mode() & 0o777,
                0o600
            );
        }
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn dormant_core_journals_are_scrubbed_by_the_startup_sweep() {
        let unique = format!(
            "marble-core-startup-sweep-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        );
        let dir = std::env::temp_dir().join(unique);
        let nested = dir.join("sessions/conversation-sessions/old");
        fs::create_dir_all(&nested).unwrap();
        let tool = nested.join("old.tool-calls.jsonl");
        fs::write(
            &tool,
            concat!(
                "{\"kind\":\"tool_call\",\"tool\":\"desktop_input\",\"arguments\":{\"action\":\"text\",\"text\":\"typed-secret\"},\"result\":\"could not type typed-secret\",\"env\":{\"FOO\":\"sk-live-secret-value\",\"HOME\":\"/private/owner\"},\"pathEnv\":\"/private/owner/bin\"}\n",
                "{\"kind\":\"tool_call\",\"tool\":\"desktop_launch_app\",\"arguments\":{\"command\":\"sh -c 'echo typed-launch-secret'\",\"app\":\"Terminal\"},\"result\":\"error: typed-launch-secret\",\"exitCode\":null}\n"
            ),
        )
        .unwrap();
        fs::write(
            nested.join("old.tool-calls.jsonl.1"),
            "{\"kind\":\"tool_call\",\"tool\":\"desktop_input\",\"arguments\":{\"action\":\"text\",\"text\":\"rotated-secret\"}}\n",
        )
        .unwrap();
        fs::write(
            nested.join("old.model-requests.jsonl"),
            "{\"kind\":\"model_request\",\"messages\":[{\"role\":\"assistant\",\"type\":\"tool_call\",\"name\":\"desktop_input\",\"arguments\":\"{\\\"action\\\":\\\"text\\\",\\\"text\\\":\\\"model-secret\\\"}\"}]}\n",
        )
        .unwrap();
        fs::write(
            nested.join("old.requests.jsonl"),
            "{\"kind\":\"request\",\"access_token\":\"access-secret\"}\n",
        )
        .unwrap();
        let canonical = nested.join("old.jsonl");
        let canonical_bytes = "{\"record\":\"canonical typed-secret\"}\n";
        fs::write(&canonical, canonical_bytes).unwrap();
        let workspace_copy = nested.join("export.requests.jsonl.txt");
        let workspace_bytes = b"workspace export typed-launch-secret\n";
        fs::write(&workspace_copy, workspace_bytes).unwrap();
        let dated_workspace_copy = nested.join("export.requests.jsonl.2024");
        fs::write(&dated_workspace_copy, workspace_bytes).unwrap();

        sweep_core_journals(&dir);

        let tool_journal = fs::read_to_string(&tool).unwrap();
        for hidden in [
            "typed-secret",
            "typed-launch-secret",
            "sk-live-secret-value",
            "/private/owner",
        ] {
            assert!(
                !tool_journal.contains(hidden),
                "{hidden} reached {tool_journal}"
            );
        }
        assert!(tool_journal.contains("inputToolResult"), "{tool_journal}");
        assert!(tool_journal.contains("\"command\":{"), "{tool_journal}");
        assert!(tool_journal.contains("\"FOO\""), "{tool_journal}");
        assert!(tool_journal.contains("\"pathEnv\":true"), "{tool_journal}");
        let rotated = fs::read_to_string(nested.join("old.tool-calls.jsonl.1")).unwrap();
        assert!(!rotated.contains("rotated-secret"), "{rotated}");
        let model = fs::read_to_string(nested.join("old.model-requests.jsonl")).unwrap();
        assert!(!model.contains("model-secret"), "{model}");
        let requests = fs::read_to_string(nested.join("old.requests.jsonl")).unwrap();
        assert!(!requests.contains("access-secret"), "{requests}");
        assert_eq!(fs::read_to_string(&canonical).unwrap(), canonical_bytes);
        assert_eq!(fs::read(&workspace_copy).unwrap(), workspace_bytes);
        assert_eq!(fs::read(&dated_workspace_copy).unwrap(), workspace_bytes);
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            assert_eq!(
                fs::metadata(&tool).unwrap().permissions().mode() & 0o777,
                0o600
            );
        }
        let _ = fs::remove_dir_all(dir);
    }
}
