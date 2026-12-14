//! Shared atomic scrubbing for newline-delimited diagnostic journals.

use serde_json::Value;
use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};

/// Whether a journal already had a complete privacy scrub recorded against its
/// current length and modification time.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum JournalScrubOutcome {
    Scrubbed,
    AlreadyClean,
}

fn unix_millis() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|elapsed| elapsed.as_millis() as u64)
        .unwrap_or_default()
}

fn file_name(path: &Path) -> String {
    path.file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_else(|| "diagnostics".into())
}

fn marker_path(path: &Path) -> PathBuf {
    path.with_file_name(format!(".{}.scrubbed-v1", file_name(path)))
}

fn file_stamp(path: &Path) -> std::io::Result<(u64, u64)> {
    let metadata = std::fs::metadata(path)?;
    let modified = metadata
        .modified()
        .ok()
        .and_then(|time| time.duration_since(std::time::UNIX_EPOCH).ok())
        .map(|duration| duration.as_nanos().min(u128::from(u64::MAX)) as u64)
        .unwrap_or_default();
    Ok((metadata.len(), modified))
}

fn marker_matches(path: &Path) -> bool {
    let Ok((len, modified)) = file_stamp(path) else {
        return false;
    };
    let Ok(marker) = std::fs::read_to_string(marker_path(path)) else {
        return false;
    };
    let Ok(marker) = serde_json::from_str::<Value>(&marker) else {
        return false;
    };
    marker["version"] == 1 && marker["len"] == len && marker["modifiedNanos"] == modified
}

/// Forget a cleanliness marker when its journal is deleted or replaced.
pub fn clear_jsonl_journal_scrubbed(path: &Path) {
    let _ = std::fs::remove_file(marker_path(path));
}

/// Rotate `path` and its numbered backups, carrying cleanliness markers with
/// the unchanged bytes. Callers still decide whether a rotation failure is
/// fatal for their particular journal.
pub fn rotate_jsonl_journal_file(
    path: &Path,
    incoming_bytes: usize,
    max_bytes: u64,
    backups: usize,
) -> std::io::Result<()> {
    if backups == 0
        || path
            .metadata()
            .map(|metadata| metadata.len() + incoming_bytes as u64 <= max_bytes)
            .unwrap_or(true)
    {
        return Ok(());
    }
    let rotated = |index: usize| {
        let mut name = path
            .file_name()
            .map(std::ffi::OsString::from)
            .unwrap_or_else(|| std::ffi::OsString::from("diagnostics.jsonl"));
        name.push(format!(".{index}"));
        path.with_file_name(name)
    };
    let oldest = rotated(backups);
    let _ = std::fs::remove_file(&oldest);
    clear_jsonl_journal_scrubbed(&oldest);
    for index in (1..backups).rev() {
        let from = rotated(index);
        let to = rotated(index + 1);
        if from.exists() {
            let was_clean = marker_matches(&from);
            std::fs::rename(&from, &to)?;
            if was_clean {
                let _ = mark_jsonl_journal_scrubbed(&to);
            } else {
                clear_jsonl_journal_scrubbed(&to);
            }
        }
    }
    if path.exists() {
        let was_clean = marker_matches(path);
        let first = rotated(1);
        std::fs::rename(path, &first)?;
        if was_clean {
            let _ = mark_jsonl_journal_scrubbed(&first);
        } else {
            clear_jsonl_journal_scrubbed(&first);
        }
    }
    Ok(())
}

/// Record that the journal's current bytes were written by redacting code or
/// have already passed a complete scrub. Appenders call this after appending a
/// row that was redacted before serialization; the next startup sweep can then
/// skip multi-megabyte clean journals instead of rewriting them once per lane.
pub fn mark_jsonl_journal_scrubbed(path: &Path) -> std::io::Result<()> {
    let (len, modified) = file_stamp(path)?;
    let marker = serde_json::json!({
        "version": 1,
        "len": len,
        "modifiedNanos": modified,
    })
    .to_string();
    let mut options = std::fs::OpenOptions::new();
    options.write(true).create(true).truncate(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600).custom_flags(libc::O_NOFOLLOW);
    }
    let mut file = options.open(marker_path(path))?;
    file.write_all(marker.as_bytes())?;
    file.sync_all()
}

fn unreadable_line(line: &[u8]) -> String {
    serde_json::json!({
        "kind": "unreadable_diagnostic",
        "redacted": true,
        "lengthBytes": line.len(),
        "lengthChars": String::from_utf8_lossy(line).chars().count(),
    })
    .to_string()
}

/// Metadata row for a journal line that cannot be parsed as JSON. Exposed so
/// host-specific row redactors share the same shape without sharing their
/// contextual rules.
pub fn unreadable_journal_line(line: &[u8]) -> String {
    unreadable_line(line)
}

fn error_result_hint(object: &serde_json::Map<String, Value>, result: &str) -> bool {
    if let Some(is_error) = object.get("isError").and_then(Value::as_bool) {
        return is_error;
    }
    if let Some(exit_code) = object.get("exitCode") {
        return exit_code.as_i64() != Some(0);
    }
    result.starts_with("error:") || result.starts_with("cancelled:")
}

fn redacted_logged_message_value(message: &mut Value) {
    let Some(object) = message.as_object_mut() else {
        return;
    };
    let Some(name) = object
        .get("name")
        .and_then(Value::as_str)
        .map(str::to_owned)
    else {
        return;
    };
    match object.get("type").and_then(Value::as_str) {
        Some("tool_call") => {
            if let Some(arguments) = object.get_mut("arguments")
                && let Some(text) = arguments.as_str()
            {
                *arguments = Value::String(crate::redact_tool_arguments_text(&name, text));
            }
        }
        Some("tool_result") => {
            if let Some(body) = object.get_mut("body")
                && let Some(text) = body.as_str()
            {
                let is_error = text.starts_with("error:") || text.starts_with("cancelled:");
                *body = Value::String(crate::redact_tool_result_text(&name, text, is_error));
            }
        }
        _ => {}
    }
}

/// Redact one persisted Core diagnostic journal row with tool-aware context.
/// Canonical session JSONL is deliberately not passed through this function:
/// it is crash-recovery state, while these journals are diagnostic copies.
pub fn redact_core_journal_row(row: &Value) -> Value {
    let mut contextual = row.clone();
    if let Some(object) = contextual.as_object_mut() {
        if let Some(env) = object.get_mut("env") {
            *env = crate::redacted_environment_journal_value(env);
        }
        if let Some(path_env) = object.get_mut("pathEnv") {
            let present = path_env.as_bool().unwrap_or(!path_env.is_null());
            *path_env = Value::Bool(present);
        }
        match object.get("kind").and_then(Value::as_str) {
            Some("model_request") => {
                if let Some(messages) = object.get_mut("messages").and_then(Value::as_array_mut) {
                    for message in messages {
                        redacted_logged_message_value(message);
                    }
                }
            }
            Some("tool_call") => {
                if let Some(tool) = object
                    .get("tool")
                    .and_then(Value::as_str)
                    .map(str::to_owned)
                {
                    if let Some(arguments) = object.get_mut("arguments") {
                        *arguments = if let Some(text) = arguments.as_str() {
                            Value::String(crate::redact_tool_arguments_text(&tool, text))
                        } else {
                            crate::redact_tool_arguments(&tool, arguments)
                        };
                    }
                    let result_is_error = object
                        .get("result")
                        .and_then(Value::as_str)
                        .map(|text| error_result_hint(object, text));
                    if let Some(result) = object.get_mut("result") {
                        if let Some(text) = result.as_str() {
                            let is_error = result_is_error.unwrap_or(false);
                            *result = crate::redact_tool_result(&tool, text, is_error);
                        } else {
                            let sensitive_input = crate::is_sensitive_input_tool(&tool);
                            let private_result =
                                sensitive_input || crate::is_private_surface_tool(&tool);
                            if private_result && result.get("redacted") != Some(&Value::Bool(true))
                            {
                                let kind = if sensitive_input {
                                    "inputToolResult"
                                } else {
                                    "surfaceToolResult"
                                };
                                *result = serde_json::json!({
                                    "redacted": true,
                                    "kind": kind,
                                });
                            }
                        }
                    }
                }
            }
            _ => {}
        }
    }
    crate::redact_value(&contextual)
}

/// Redact one Core diagnostic JSONL row. Invalid UTF-8 and malformed JSON are
/// reduced to size metadata rather than causing the surrounding journal to be
/// left untouched.
pub fn redact_core_journal_line(line: &[u8]) -> String {
    let text = String::from_utf8_lossy(line);
    match serde_json::from_str::<Value>(&text) {
        Ok(row) if row.is_object() => redact_core_journal_row(&row).to_string(),
        _ => unreadable_line(line),
    }
}

/// Atomically rewrite one newline-delimited diagnostic journal through
/// `redact_line`, preserving owner-only permissions and tolerating invalid
/// UTF-8 row fragments. A marker keyed to the file's length and modification
/// time makes repeat startup sweeps cheap; marker failure never undoes the
/// privacy scrub itself.
pub fn scrub_jsonl_journal_file(
    path: &Path,
    redact_line: impl Fn(&[u8]) -> String,
) -> std::io::Result<JournalScrubOutcome> {
    let metadata = match std::fs::symlink_metadata(path) {
        Ok(metadata) => metadata,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            return Ok(JournalScrubOutcome::AlreadyClean);
        }
        Err(error) => return Err(error),
    };
    if !metadata.file_type().is_file() {
        return Ok(JournalScrubOutcome::AlreadyClean);
    }
    if marker_matches(path) {
        return Ok(JournalScrubOutcome::AlreadyClean);
    }

    let mut input_options = std::fs::OpenOptions::new();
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
        file_name(path),
        std::process::id(),
        unix_millis()
    ));
    let mut options = std::fs::OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600).custom_flags(libc::O_NOFOLLOW);
    }
    let mut output = match options.open(&temporary) {
        Ok(output) => output,
        Err(error) => {
            let _ = std::fs::remove_file(&temporary);
            return Err(error);
        }
    };
    let result = (|| {
        let mut line = Vec::new();
        loop {
            line.clear();
            if reader.read_until(b'\n', &mut line)? == 0 {
                break;
            }
            let mut content_end = line.len();
            if line[..content_end].ends_with(b"\n") {
                content_end -= 1;
                if line[..content_end].ends_with(b"\r") {
                    content_end -= 1;
                }
            }
            let content = &line[..content_end];
            if content.iter().all(|byte| byte.is_ascii_whitespace()) {
                output.write_all(&line)?;
            } else {
                output.write_all(redact_line(content).as_bytes())?;
                output.write_all(b"\n")?;
            }
        }
        output.sync_all()
    })();
    drop(reader);
    drop(output);
    if let Err(error) = result {
        let _ = std::fs::remove_file(&temporary);
        return Err(error);
    }
    if let Err(error) = std::fs::rename(&temporary, path) {
        let _ = std::fs::remove_file(&temporary);
        return Err(error);
    }
    if let Some(parent) = path.parent()
        && let Ok(directory) = std::fs::File::open(parent)
    {
        let _ = directory.sync_all();
    }
    let _ = mark_jsonl_journal_scrubbed(path);
    Ok(JournalScrubOutcome::Scrubbed)
}

/// Scrub one Core diagnostic journal and its contextual tool rows.
pub fn scrub_core_journal_file(path: &Path) -> std::io::Result<JournalScrubOutcome> {
    scrub_jsonl_journal_file(path, redact_core_journal_line)
}
