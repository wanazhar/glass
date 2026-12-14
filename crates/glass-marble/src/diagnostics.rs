//! Redacted diagnostic journals for the self-hosted host and its phones.
//!
//! These logs are debugging data, not analytics: they stay in the operator's
//! data directory, are written owner-only, and every value passes through the
//! shared redaction layer before serialization.

use serde_json::{Value, json};
use std::fs;
use std::io::{BufRead, BufReader, Write};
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

fn redacted_journal_line(line: &str) -> String {
    match serde_json::from_str::<Value>(line) {
        Ok(row) if row.is_object() => redacted_journal_row(&row).to_string(),
        _ => json!({
            "kind": "unreadable_diagnostic",
            "redacted": true,
            "lengthBytes": line.len(),
            "lengthChars": line.chars().count(),
        })
        .to_string(),
    }
}

fn scrub_file(path: &Path) -> std::io::Result<()> {
    let metadata = fs::symlink_metadata(path)?;
    if !metadata.file_type().is_file() {
        return Ok(());
    }
    let mut input_options = fs::OpenOptions::new();
    input_options.read(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        input_options.custom_flags(libc::O_NOFOLLOW);
    }
    let input = input_options.open(path)?;
    let mut reader = BufReader::new(input);
    let temporary = path.with_file_name(format!(
        ".{}.scrub-{}-{}",
        path.file_name()
            .map(|name| name.to_string_lossy())
            .unwrap_or_else(|| "diagnostics".into()),
        std::process::id(),
        unix_millis()
    ));
    let mut options = fs::OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600).custom_flags(libc::O_NOFOLLOW);
    }
    let mut output = match options.open(&temporary) {
        Ok(output) => output,
        Err(error) => {
            let _ = fs::remove_file(&temporary);
            return Err(error);
        }
    };
    let result = (|| {
        let mut line = String::new();
        loop {
            line.clear();
            if reader.read_line(&mut line)? == 0 {
                break;
            }
            let content = line.strip_suffix('\n').unwrap_or(&line);
            let content = content.strip_suffix('\r').unwrap_or(content);
            if content.trim().is_empty() {
                output.write_all(line.as_bytes())?;
            } else {
                output.write_all(redacted_journal_line(content).as_bytes())?;
                output.write_all(b"\n")?;
            }
        }
        output.sync_all()
    })();
    drop(reader);
    drop(output);
    if let Err(error) = result {
        let _ = fs::remove_file(&temporary);
        return Err(error);
    }
    if let Err(error) = fs::rename(&temporary, path) {
        let _ = fs::remove_file(&temporary);
        return Err(error);
    }
    if let Some(parent) = path.parent()
        && let Ok(directory) = fs::File::open(parent)
    {
        let _ = directory.sync_all();
    }
    Ok(())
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
                name.contains(".jsonl") && !name.contains(".scrub-")
            })
            .unwrap_or(false);
        if journal && let Err(error) = scrub_file(&path) {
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
            if let Some(result) = object.get_mut("result") {
                if let Some(text) = result.as_str() {
                    *result = glass_redaction::redact_tool_result(&tool, text);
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
}
