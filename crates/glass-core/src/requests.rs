//! Request diagnostics: one metadata row per request plus a redacted full
//! request/tool journal for local debugging. Text is complete; image bytes are
//! represented by metadata because pixels cannot be redacted reliably.
use crate::{
    provider::{Event, Request},
    session::Session,
};
use serde::{Deserialize, Serialize};
use std::{
    io::{BufRead, BufReader, Read, Write},
    path::{Path, PathBuf},
    sync::atomic::{AtomicU64, Ordering},
    time::Instant,
};

static NEXT_TRACE_ID: AtomicU64 = AtomicU64::new(1);

pub(crate) fn next_trace_id() -> u64 {
    NEXT_TRACE_ID.fetch_add(1, Ordering::Relaxed)
}

pub(crate) fn diagnostic_phase(
    trace_id: u64,
    workflow: &str,
    phase: &str,
    elapsed_us: Option<u128>,
    runtime_turn_hash: Option<&str>,
) {
    let Some(trace_path) = std::env::var_os("GLASS_RUNTIME_DIAGNOSTIC_TRACE") else {
        return;
    };
    let trace_path = PathBuf::from(trace_path).with_extension("provider.jsonl");
    let Ok(mut file) = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(&trace_path)
    else {
        return;
    };
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        if let Ok(metadata) = file.metadata() {
            let mut permissions = metadata.permissions();
            permissions.set_mode(0o600);
            let _ = file.set_permissions(permissions);
        }
    }
    let record = serde_json::json!({
        "component": "core_provider",
        "phase": phase,
        "trace_id": trace_id,
        "elapsed_us": elapsed_us,
        "workflow": workflow
    });
    let mut record = record;
    if let Some(runtime_turn_hash) = runtime_turn_hash {
        record["runtime_turn_hash"] = serde_json::json!(runtime_turn_hash);
    }
    let _ = writeln!(file, "{record}");
}
#[derive(Default, Clone, Serialize, Deserialize)]
pub struct Snapshot {
    model: String,
    system: String,
    tools: String,
    prefix: String,
    messages: Vec<String>,
    #[serde(default)]
    sources: std::collections::BTreeMap<String, String>,
    estimated_tokens: u32,
}
fn hash(bytes: &[u8]) -> String {
    crate::hashing::sha256(bytes)
}
fn message_hash(m: &glass_mod_api::Message) -> String {
    use glass_mod_api::Message;
    let mut digest = ring::digest::Context::new(&ring::digest::SHA256);
    let redacted_arguments;
    let redacted_body;
    let (tag, fields, count): (&str, [&str; 3], usize) = match m {
        Message::User(t) => ("user", [t, "", ""], 1),
        Message::Assistant(t) => ("assistant", [t, "", ""], 1),
        Message::ChatReasoning {
            content,
            assistant_hash,
            ..
        } => (
            "chat_reasoning",
            [
                content.as_deref().unwrap_or(""),
                assistant_hash.as_deref().unwrap_or(""),
                "",
            ],
            2,
        ),
        Message::System(t) => ("system", [t, "", ""], 1),
        Message::ToolCall {
            id,
            name,
            arguments,
        } => {
            redacted_arguments = glass_redaction::redact_tool_arguments_text(name, arguments);
            ("call", [id, name, redacted_arguments.as_str()], 3)
        }
        Message::ToolResult {
            call_id,
            name,
            body,
        } => {
            redacted_body = glass_redaction::redact_tool_result_text(name, body);
            ("result", [call_id, name, redacted_body.as_str()], 3)
        }
        Message::Image { media_type, data } => ("image", [media_type, data, ""], 2),
    };
    digest.update(tag.as_bytes());
    for field in fields.into_iter().take(count) {
        digest.update(&(field.len() as u64).to_le_bytes());
        digest.update(field.as_bytes());
    }
    if let Message::ChatReasoning { tool_call_ids, .. } = m {
        for id in tool_call_ids {
            digest.update(&(id.len() as u64).to_le_bytes());
            digest.update(id.as_bytes());
        }
    }
    crate::hashing::hex(digest.finish().as_ref())
}
impl Snapshot {
    pub fn capture(req: &Request<'_>) -> Self {
        let system = hash(req.system.as_bytes());
        let tools = hash(&serde_json::to_vec(req.tools).unwrap_or_default());
        // A fingerprint, not a prediction of a provider's cache key.
        let prefix = hash(format!("{}:{system}:{tools}", req.model).as_bytes());
        let messages = req.messages.iter().map(message_hash).collect();
        let mut sources = std::collections::BTreeMap::new();
        for tag in [
            "project_instructions",
            "attached_file",
            "project_memory",
            "neuralnets",
        ] {
            for rest in req.system.split(&format!("<{tag} path=")).skip(1).take(128) {
                if let Some((path, body)) = rest.split_once(">\n")
                    && let Some((body, _)) = body.split_once(&format!("</{tag}>"))
                {
                    sources.insert(
                        format!(
                            "{tag}:{}",
                            glass_tui::text::clip(&glass_tui::markdown::sanitize(path), 512)
                        ),
                        hash(body.as_bytes()),
                    );
                }
            }
        }
        Self {
            model: req.model.into(),
            system,
            tools,
            prefix,
            messages,
            sources,
            estimated_tokens: crate::provider::default_estimate(req.messages).saturating_add(
                (req.system.len()
                    + req
                        .tools
                        .iter()
                        .map(|(n, d, s)| n.len() + d.len() + s.len())
                        .sum::<usize>())
                .div_ceil(4)
                .try_into()
                .unwrap_or(u32::MAX),
            ),
        }
    }
    fn delta(&self, before: Option<&Self>) -> serde_json::Value {
        let Some(before) = before else {
            return serde_json::json!({"baseline":true,"message_count":self.messages.len(),"estimated_tokens":self.estimated_tokens});
        };
        let unchanged = self
            .messages
            .iter()
            .zip(&before.messages)
            .take_while(|(a, b)| a == b)
            .count();
        let changed_sources = self
            .sources
            .iter()
            .filter(|(key, value)| before.sources.get(*key) != Some(*value))
            .map(|(key, _)| key)
            .collect::<Vec<_>>();
        let removed_sources = before
            .sources
            .keys()
            .filter(|key| !self.sources.contains_key(*key))
            .collect::<Vec<_>>();
        serde_json::json!({"baseline":false,"added_or_changed_sources":changed_sources,"removed_sources":removed_sources,"model_changed":self.model!=before.model,"system_changed":self.system!=before.system,
            "tools_changed":self.tools!=before.tools,"prefix_changed":self.prefix!=before.prefix,"unchanged_message_prefix":unchanged,
            "new_or_changed_messages":self.messages.len()-unchanged,"previous_tail_messages":before.messages.len()-unchanged,
            "estimated_token_delta":i64::from(self.estimated_tokens)-i64::from(before.estimated_tokens)})
    }
}
pub struct Trace {
    trace_id: u64,
    runtime_turn_hash: Option<String>,
    path: PathBuf,
    background: bool,
    workflow: &'static str,
    raw_record: Option<usize>,
    rate: Option<crate::pricing::RateCard>,
    serving_model: Option<String>,
    started: Instant,
    first_event: Option<u128>,
    text_bytes: usize,
    reasoning_bytes: usize,
    calls: usize,
    retries: usize,
    usage: Option<crate::provider::Usage>,
    outcome: String,
    snapshot: Snapshot,
    delta: serde_json::Value,
}
impl Trace {
    pub fn begin(session: &Session, req: &Request<'_>) -> Self {
        Self::at(&session.path, req, false, "agent", next_trace_id(), None)
    }
    pub(crate) fn begin_correlated(
        session: &Session,
        req: &Request<'_>,
        trace_id: u64,
        runtime_turn_hash: Option<String>,
    ) -> Self {
        Self::at(
            &session.path,
            req,
            false,
            "agent",
            trace_id,
            runtime_turn_hash,
        )
    }
    pub fn compaction(session: &Session, req: &Request<'_>) -> Self {
        let mut trace = Self::at(
            &session.path,
            req,
            false,
            "compaction",
            next_trace_id(),
            None,
        );
        trace.raw_record = Some(session.log_len());
        trace
    }
    pub fn background(path: &Path, req: &Request<'_>) -> Self {
        Self::at(path, req, true, "cache_warmer", next_trace_id(), None)
    }
    fn at(
        path: &Path,
        req: &Request<'_>,
        background: bool,
        workflow: &'static str,
        trace_id: u64,
        runtime_turn_hash: Option<String>,
    ) -> Self {
        let snapshot = Snapshot::capture(req);
        log_full_request(path, req, workflow, trace_id);
        let previous = bounded(&path.with_extension("request-last.json"), 256 * 1024)
            .ok()
            .and_then(|bytes| serde_json::from_slice::<Snapshot>(&bytes).ok());
        let delta = snapshot.delta(previous.as_ref());
        Self {
            trace_id,
            runtime_turn_hash,
            path: path.to_owned(),
            background,
            workflow,
            raw_record: None,
            rate: None,
            serving_model: None,
            started: Instant::now(),
            first_event: None,
            text_bytes: 0,
            reasoning_bytes: 0,
            calls: 0,
            retries: 0,
            usage: None,
            outcome: "interrupted or request setup failed".into(),
            snapshot,
            delta,
        }
        .with_diagnostic_start()
    }
    fn with_diagnostic_start(self) -> Self {
        diagnostic_phase(
            self.trace_id,
            self.workflow,
            "provider_request_begin",
            None,
            self.runtime_turn_hash.as_deref(),
        );
        self
    }
    pub fn trace_id(&self) -> u64 {
        self.trace_id
    }
    pub fn pricing(&mut self, rate: Option<crate::pricing::RateCard>) {
        self.rate = rate;
    }
    pub fn serving(&mut self, model: &str, rate: Option<crate::pricing::RateCard>) {
        self.serving_model = Some(model.to_owned());
        self.rate = rate;
    }
    pub fn retry(&mut self) {
        self.retries += 1;
    }
    pub fn event(&mut self, event: &Event) {
        self.stream_event_received(event);
        match event {
            Event::Text(t) => self.text_bytes += t.len(),
            Event::Reasoning(t) => self.reasoning_bytes += t.len(),
            Event::ToolCall { .. } => self.calls += 1,
            Event::Usage(u) => self.usage = Some(*u),
            Event::Done if self.outcome == "interrupted or request setup failed" => {
                self.outcome = "completed".into()
            }
            Event::Error(e) => self.outcome = crate::live::sanitize_provider_detail(e),
            _ => {}
        }
        if matches!(event, Event::Done) {
            diagnostic_phase(
                self.trace_id,
                self.workflow,
                "provider_stream_complete",
                Some(self.started.elapsed().as_micros()),
                self.runtime_turn_hash.as_deref(),
            );
        }
    }
    pub fn stream_event_received(&mut self, _event: &Event) {
        if self.first_event.is_none() {
            self.first_event = Some(self.started.elapsed().as_millis());
            diagnostic_phase(
                self.trace_id,
                self.workflow,
                "provider_first_stream_event",
                Some(self.started.elapsed().as_micros()),
                self.runtime_turn_hash.as_deref(),
            );
        }
    }
    pub fn outcome(&mut self, outcome: &str) {
        self.outcome = outcome.into();
    }
}
impl Drop for Trace {
    fn drop(&mut self) {
        diagnostic_phase(
            self.trace_id,
            self.workflow,
            "provider_request_complete",
            Some(self.started.elapsed().as_micros()),
            self.runtime_turn_hash.as_deref(),
        );
        let usage=self.usage.map(|u|serde_json::json!({"input":u.input,"cache_read":u.cache_read,"cache_write":u.cache_write,"output":u.output}));
        let report = serde_json::json!({"kind":self.workflow,"raw_record_at_request":self.raw_record,"cost_usd":self.rate.zip(self.usage).map(|(rate,usage)|rate.cost(&usage)),"model_requested":self.snapshot.model,"model_served":self.serving_model,"elapsed_ms":self.started.elapsed().as_millis(),"first_event_ms":self.first_event,
            "text_bytes":self.text_bytes,"reasoning_bytes":self.reasoning_bytes,"tool_calls":self.calls,"transport_retries":self.retries,"outcome":self.outcome,
            "usage":usage,"context_delta":self.delta,"prefix_fingerprint":self.snapshot.prefix,
            "cache_note":"Prefix fingerprint is not a provider cache key. Missing usage cannot establish cache behavior."});
        let summary_started = Instant::now();
        diagnostic_phase(
            self.trace_id,
            self.workflow,
            "request_summary_append_begin",
            None,
            self.runtime_turn_hash.as_deref(),
        );
        let summary_result = append(&self.path.with_extension("requests.jsonl"), &report);
        diagnostic_phase(
            self.trace_id,
            self.workflow,
            if summary_result.is_ok() {
                "request_summary_append_complete"
            } else {
                "request_summary_append_error"
            },
            Some(summary_started.elapsed().as_micros()),
            self.runtime_turn_hash.as_deref(),
        );
        let result = summary_result.and_then(|()| {
            if self.background || self.workflow == "compaction" {
                return Ok(());
            }
            let snapshot_started = Instant::now();
            diagnostic_phase(
                self.trace_id,
                self.workflow,
                "request_snapshot_write_begin",
                None,
                self.runtime_turn_hash.as_deref(),
            );
            let snapshot_result = crate::auth::secure_write(
                &self.path.with_extension("request-last.json"),
                &serde_json::to_vec(&self.snapshot).map_err(|e| e.to_string())?,
            );
            diagnostic_phase(
                self.trace_id,
                self.workflow,
                if snapshot_result.is_ok() {
                    "request_snapshot_write_complete"
                } else {
                    "request_snapshot_write_error"
                },
                Some(snapshot_started.elapsed().as_micros()),
                self.runtime_turn_hash.as_deref(),
            );
            snapshot_result
        });
        if result.is_err() {
            eprintln!("request diagnostics could not be saved; session output is unaffected");
        }
    }
}
pub fn bounded(path: &Path, cap: usize) -> Result<Vec<u8>, String> {
    let mut options = std::fs::OpenOptions::new();
    options.read(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK);
    }
    let mut file = options.open(path).map_err(|e| e.to_string())?;
    if !file.metadata().map_err(|e| e.to_string())?.is_file() {
        return Err("Choose a regular file".into());
    }
    let mut bytes = Vec::new();
    std::io::Read::by_ref(&mut file)
        .take(cap as u64 + 1)
        .read_to_end(&mut bytes)
        .map_err(|e| e.to_string())?;
    if bytes.len() > cap {
        return Err(format!("File exceeds {cap} byte limit"));
    }
    Ok(bytes)
}

/// Read a regular file under a strict byte cap, returning `None` only when the
/// path itself does not exist. Other I/O failures remain visible to callers.
pub fn bounded_optional(path: &Path, cap: usize) -> Result<Option<Vec<u8>>, String> {
    let mut options = std::fs::OpenOptions::new();
    options.read(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK);
    }
    let mut file = match options.open(path) {
        Ok(file) => file,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(error.to_string()),
    };
    if !file.metadata().map_err(|e| e.to_string())?.is_file() {
        return Err("Choose a regular file".into());
    }
    let mut bytes = Vec::new();
    std::io::Read::by_ref(&mut file)
        .take(cap as u64 + 1)
        .read_to_end(&mut bytes)
        .map_err(|e| e.to_string())?;
    if bytes.len() > cap {
        return Err(format!("File exceeds {cap} byte limit"));
    }
    Ok(Some(bytes))
}
fn diagnostic_write_lock() -> std::sync::MutexGuard<'static, ()> {
    static WRITE_LOCK: std::sync::OnceLock<std::sync::Mutex<()>> = std::sync::OnceLock::new();
    WRITE_LOCK
        .get_or_init(|| std::sync::Mutex::new(()))
        .lock()
        .unwrap_or_else(|error| error.into_inner())
}

fn redacted_logged_message_value(message: &mut serde_json::Value) {
    let Some(object) = message.as_object_mut() else {
        return;
    };
    let Some(name) = object
        .get("name")
        .and_then(serde_json::Value::as_str)
        .map(str::to_owned)
    else {
        return;
    };
    match object.get("type").and_then(serde_json::Value::as_str) {
        Some("tool_call") => {
            if let Some(arguments) = object.get_mut("arguments")
                && let Some(text) = arguments.as_str()
            {
                *arguments = serde_json::Value::String(
                    glass_redaction::redact_tool_arguments_text(&name, text),
                );
            }
        }
        Some("tool_result") => {
            if let Some(body) = object.get_mut("body")
                && let Some(text) = body.as_str()
            {
                *body = serde_json::Value::String(glass_redaction::redact_tool_result_text(
                    &name, text,
                ));
            }
        }
        _ => {}
    }
}

fn redacted_journal_row(row: &serde_json::Value) -> serde_json::Value {
    let mut contextual = row.clone();
    if let Some(object) = contextual.as_object_mut() {
        match object.get("kind").and_then(serde_json::Value::as_str) {
            Some("model_request") => {
                if let Some(messages) = object
                    .get_mut("messages")
                    .and_then(serde_json::Value::as_array_mut)
                {
                    for message in messages {
                        redacted_logged_message_value(message);
                    }
                }
            }
            Some("tool_call") => {
                if let Some(tool) = object
                    .get("tool")
                    .and_then(serde_json::Value::as_str)
                    .map(str::to_owned)
                {
                    if let Some(arguments) = object.get_mut("arguments") {
                        *arguments = if let Some(text) = arguments.as_str() {
                            serde_json::Value::String(glass_redaction::redact_tool_arguments_text(
                                &tool, text,
                            ))
                        } else {
                            glass_redaction::redact_tool_arguments(&tool, arguments)
                        };
                    }
                    if let Some(result) = object.get_mut("result") {
                        if let Some(text) = result.as_str() {
                            *result = glass_redaction::redact_tool_result(&tool, text);
                        } else {
                            let sensitive_input = glass_redaction::is_sensitive_input_tool(&tool);
                            let private_result =
                                sensitive_input || glass_redaction::is_private_surface_tool(&tool);
                            if private_result
                                && result.get("redacted") != Some(&serde_json::Value::Bool(true))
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
    glass_redaction::redact_value(&contextual)
}

fn redacted_journal_line(line: &str) -> String {
    match serde_json::from_str::<serde_json::Value>(line) {
        Ok(row) if row.is_object() => redacted_journal_row(&row).to_string(),
        _ => serde_json::json!({
            "kind": "unreadable_diagnostic",
            "redacted": true,
            "lengthBytes": line.len(),
            "lengthChars": line.chars().count(),
        })
        .to_string(),
    }
}

fn scrub_file(path: &Path) -> Result<(), String> {
    let metadata = std::fs::symlink_metadata(path).map_err(|error| error.to_string())?;
    if !metadata.file_type().is_file() {
        return Ok(());
    }
    let mut input_options = std::fs::OpenOptions::new();
    input_options.read(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        input_options.custom_flags(libc::O_NOFOLLOW);
    }
    let input = input_options
        .open(path)
        .map_err(|error| error.to_string())?;
    let mut reader = BufReader::new(input);
    let temporary = path.with_file_name(format!(
        ".{}.scrub-{}-{}",
        path.file_name()
            .map(|name| name.to_string_lossy())
            .unwrap_or_else(|| "diagnostics".into()),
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
            return Err(error.to_string());
        }
    };
    let result = (|| {
        let mut line = String::new();
        loop {
            line.clear();
            if reader
                .read_line(&mut line)
                .map_err(|error| error.to_string())?
                == 0
            {
                break;
            }
            let content = line.strip_suffix('\n').unwrap_or(&line);
            let content = content.strip_suffix('\r').unwrap_or(content);
            if content.trim().is_empty() {
                output
                    .write_all(line.as_bytes())
                    .map_err(|error| error.to_string())?;
            } else {
                output
                    .write_all(redacted_journal_line(content).as_bytes())
                    .map_err(|error| error.to_string())?;
                output.write_all(b"\n").map_err(|error| error.to_string())?;
            }
        }
        output.sync_all().map_err(|error| error.to_string())
    })();
    drop(reader);
    drop(output);
    if let Err(error) = result {
        let _ = std::fs::remove_file(&temporary);
        return Err(error);
    }
    if let Err(error) = std::fs::rename(&temporary, path) {
        let _ = std::fs::remove_file(&temporary);
        return Err(error.to_string());
    }
    if let Some(parent) = path.parent()
        && let Ok(directory) = std::fs::File::open(parent)
    {
        let _ = directory.sync_all();
    }
    Ok(())
}

fn scrub_journal_once(path: &Path) {
    static SCRUBBED: std::sync::OnceLock<std::sync::Mutex<std::collections::HashSet<PathBuf>>> =
        std::sync::OnceLock::new();
    let first = {
        let mut scrubbed = SCRUBBED
            .get_or_init(|| std::sync::Mutex::new(std::collections::HashSet::new()))
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        if scrubbed.len() >= 4096 {
            scrubbed.clear();
        }
        scrubbed.insert(path.to_path_buf())
    };
    if !first {
        return;
    }
    let mut complete = true;
    for candidate in (0..=2).map(|index| {
        if index == 0 {
            path.to_path_buf()
        } else {
            PathBuf::from(format!("{}.{index}", path.display()))
        }
    }) {
        if candidate.exists() && scrub_file(&candidate).is_err() {
            complete = false;
        }
    }
    if !complete {
        let mut scrubbed = SCRUBBED
            .get_or_init(|| std::sync::Mutex::new(std::collections::HashSet::new()))
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        scrubbed.remove(path);
    }
}

fn append(path: &Path, value: &serde_json::Value) -> Result<(), String> {
    const MAX_LOG_BYTES: u64 = 16 * 1024 * 1024;
    const LOG_BACKUPS: usize = 2;
    let _write = diagnostic_write_lock();
    scrub_journal_once(path);
    if path
        .metadata()
        .map(|metadata| metadata.is_file() && metadata.len() >= MAX_LOG_BYTES)
        .unwrap_or(false)
    {
        for index in (1..=LOG_BACKUPS).rev() {
            let from = if index == 1 {
                path.to_path_buf()
            } else {
                PathBuf::from(format!("{}.{}", path.display(), index - 1))
            };
            let to = PathBuf::from(format!("{}.{}", path.display(), index));
            if index == LOG_BACKUPS {
                let _ = std::fs::remove_file(&to);
            }
            if from.is_file() {
                let _ = std::fs::rename(&from, &to);
            }
        }
    }
    let mut options = std::fs::OpenOptions::new();
    options.append(true).create(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options
            .mode(0o600)
            .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK);
    }
    let mut file = options.open(path).map_err(|e| e.to_string())?;
    if !file.metadata().map_err(|e| e.to_string())?.is_file() {
        return Err("Diagnostics path is not a regular file".into());
    }
    let mut bytes = serde_json::to_vec(value).map_err(|e| e.to_string())?;
    bytes.push(b'\n');
    file.write_all(&bytes).map_err(|e| e.to_string())
}

fn tool_child_environments()
-> &'static std::sync::Mutex<std::collections::HashMap<String, serde_json::Value>> {
    static ENVIRONMENTS: std::sync::OnceLock<
        std::sync::Mutex<std::collections::HashMap<String, serde_json::Value>>,
    > = std::sync::OnceLock::new();
    ENVIRONMENTS.get_or_init(|| std::sync::Mutex::new(std::collections::HashMap::new()))
}

/// Remember the exact environment a tool child was spawned with until the
/// central tool-finishing path writes the call's diagnostic row. Keyed by call
/// id because shell commands finish on worker threads; thread-local state
/// never makes it back to the agent thread that writes the row.
pub(crate) fn note_tool_child_environment(call_id: &str, entries: Vec<(String, String)>) {
    let path = entries
        .iter()
        .find(|(key, _)| key == "PATH")
        .map(|(_, value)| glass_redaction::redact_text(value));
    // Values never reach the diagnostic row: names only, PATH with its
    // entries redacted. A credential-shaped value is shaped exactly unlike
    // its key — AWS_ACCESS_KEY_ID, DATABASE_URL, every *_DSN — so no key
    // list can keep up with them, and none are written.
    let env = glass_redaction::environment_names_entries(&entries);
    let mut environments = tool_child_environments()
        .lock()
        .unwrap_or_else(|error| error.into_inner());
    // Extension-nested calls do not reach the central finishing path. Bound
    // the map so those internal executions cannot grow it forever.
    if environments.len() >= 256 {
        environments.clear();
    }
    environments.insert(
        call_id.to_owned(),
        serde_json::json!({
            "env": env,
            "pathEnv": path,
        }),
    );
}

pub(crate) fn take_tool_child_environment(call_id: &str) -> Option<serde_json::Value> {
    tool_child_environments()
        .lock()
        .unwrap_or_else(|error| error.into_inner())
        .remove(call_id)
}

fn unix_millis() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|elapsed| elapsed.as_millis() as u64)
        .unwrap_or_default()
}

fn logged_message(message: &glass_mod_api::Message) -> serde_json::Value {
    use glass_mod_api::Message;
    match message {
        Message::User(text) => serde_json::json!({
            "role": "user",
            "type": "text",
            "text": glass_redaction::redact_text(text),
        }),
        Message::Assistant(text) => serde_json::json!({
            "role": "assistant",
            "type": "text",
            "text": glass_redaction::redact_text(text),
        }),
        Message::System(text) => serde_json::json!({
            "role": "system",
            "type": "text",
            "text": glass_redaction::redact_text(text),
        }),
        Message::ChatReasoning {
            content,
            assistant_hash,
            tool_call_ids,
        } => serde_json::json!({
            "role": "assistant",
            "type": "chat_reasoning",
            "content": content.as_deref().map(glass_redaction::redact_text),
            "assistantHash": assistant_hash,
            "toolCallIds": tool_call_ids,
        }),
        Message::ToolCall {
            id,
            name,
            arguments,
        } => serde_json::json!({
            "role": "assistant",
            "type": "tool_call",
            "id": id,
            "name": name,
            "arguments": glass_redaction::redact_tool_arguments_text(name, arguments),
        }),
        Message::ToolResult {
            call_id,
            name,
            body,
        } => serde_json::json!({
            "role": "user",
            "type": "tool_result",
            "callId": call_id,
            "name": name,
            "body": glass_redaction::redact_tool_result_text(name, body),
        }),
        Message::Image { media_type, data } => serde_json::json!({
            "role": "user",
            "type": "image",
            "mediaType": media_type,
            "base64Bytes": data.len(),
            "sha256": hash(data.as_bytes()),
            "data": "[omitted: image pixels cannot be redacted reliably]",
        }),
    }
}

/// Write the exact redacted model request, including every tool schema the
/// model was offered. This is intentionally separate from the bounded summary
/// rows: debugging routing and tool-use failures requires the real catalogue,
/// not a fingerprint of it.
fn log_full_request(path: &Path, req: &Request<'_>, workflow: &str, trace_id: u64) {
    let record = serde_json::json!({
        "kind": "model_request",
        "timestampUnixMs": unix_millis(),
        "traceId": trace_id,
        "workflow": workflow,
        "role": std::env::var("GLASS_MARBLE_ROLE").ok(),
        "marbleId": std::env::var("GLASS_MARBLE_ID").ok(),
        "lane": std::env::var("GLASS_MARBLE_LANE").ok(),
        "sessionPath": path,
        "cwd": std::env::current_dir().ok(),
        "model": req.model,
        "maxTokens": req.max_tokens,
        "reasoningBudget": req.reasoning,
        "system": glass_redaction::redact_text(req.system),
        "messages": req.messages.iter().map(logged_message).collect::<Vec<_>>(),
        "tools": req.tools.iter().map(|(name, description, schema)| {
            serde_json::json!({
                "name": name,
                "description": glass_redaction::redact_text(description),
                "schema": glass_redaction::redact_text(schema),
            })
        }).collect::<Vec<_>>(),
    });
    let _ = append(&path.with_extension("model-requests.jsonl"), &record);
}

/// Log one finished tool call with the execution context that explains PATH,
/// cwd and environment-sensitive failures. Host-mediated tools are also logged
/// by the Marble host with the narrower host execution context; the duplicate
/// correlation id is the tool call id.
pub(crate) fn log_tool_call(
    session_path: &Path,
    session_id: &str,
    workspace: &Path,
    call: &glass_mod_api::ToolCall,
    outcome: &crate::tools::Outcome,
    duration_ms: Option<u128>,
    child_environment: Option<serde_json::Value>,
) {
    let arguments = serde_json::from_str::<serde_json::Value>(&call.arguments)
        .map(|value| glass_redaction::redact_tool_arguments(&call.name, &value))
        .unwrap_or_else(|_| {
            let redacted = glass_redaction::redact_tool_arguments_text(&call.name, &call.arguments);
            serde_json::from_str::<serde_json::Value>(&redacted)
                .unwrap_or(serde_json::Value::String(redacted))
        });
    let child_environment = child_environment.or_else(|| take_tool_child_environment(&call.id));
    let process_env = glass_redaction::environment_names();
    let env = child_environment
        .as_ref()
        .and_then(|value| value.get("env").cloned())
        .unwrap_or(process_env);
    let path_env = child_environment
        .as_ref()
        .and_then(|value| value.get("pathEnv").cloned())
        .filter(|value| !value.is_null())
        .unwrap_or_else(|| {
            std::env::var("PATH")
                .ok()
                .map(|value| serde_json::json!(glass_redaction::redact_text(&value)))
                .unwrap_or(serde_json::Value::Null)
        });
    let record = serde_json::json!({
        "kind": "tool_call",
        "timestampUnixMs": unix_millis(),
        "sessionId": session_id,
        "sessionPath": session_path,
        "role": std::env::var("GLASS_MARBLE_ROLE").ok(),
        "marbleId": std::env::var("GLASS_MARBLE_ID").ok(),
        "lane": std::env::var("GLASS_MARBLE_LANE").ok(),
        "callId": call.id,
        "tool": call.name,
        "arguments": arguments,
        "result": glass_redaction::redact_tool_result(&call.name, &outcome.body),
        "resultBytes": outcome.body.len(),
        "truncated": outcome.truncated,
        "exitCode": outcome.exit_code,
        "durationMs": duration_ms,
        "cwd": workspace,
        "pathEnv": path_env,
        "env": env,
    });
    let _ = append(&session_path.with_extension("tool-calls.jsonl"), &record);
}
pub fn reports(path: &Path) -> Result<Vec<serde_json::Value>, String> {
    tail(&path.with_extension("requests.jsonl"))
}
pub fn tail(path: &Path) -> Result<Vec<serde_json::Value>, String> {
    tail_window(path).map(|(rows, _)| rows)
}

pub fn tail_window(path: &Path) -> Result<(Vec<serde_json::Value>, bool), String> {
    // Tail-only reads keep long sessions cheap; a partial first row is skipped.
    use std::io::{Seek, SeekFrom};
    let mut options = std::fs::OpenOptions::new();
    options.read(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK);
    }
    let mut file = match options.open(path) {
        Ok(f) => f,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok((Vec::new(), true)),
        Err(e) => return Err(e.to_string()),
    };
    let metadata = file.metadata().map_err(|e| e.to_string())?;
    if !metadata.is_file() {
        return Err("Invalid diagnostics file".into());
    }
    let offset = metadata.len().saturating_sub(256 * 1024);
    file.seek(SeekFrom::Start(offset))
        .map_err(|e| e.to_string())?;
    let mut reader = BufReader::new(file.take(256 * 1024));
    if offset > 0 {
        let mut partial = Vec::new();
        reader
            .read_until(b'\n', &mut partial)
            .map_err(|e| e.to_string())?;
    }
    let mut rows = reader
        .split(b'\n')
        .map_while(Result::ok)
        .filter_map(|s| serde_json::from_slice(&s).ok())
        .collect::<Vec<_>>();
    let complete = offset == 0 && rows.len() <= 100;
    if rows.len() > 100 {
        rows.drain(..rows.len() - 100);
    }
    Ok((rows, complete))
}
pub fn view(keys: &crate::input::KeyReader, session: &Session) {
    match reports(&session.path) {
        Ok(rows) => {
            let labels = rows
                .iter()
                .enumerate()
                .rev()
                .map(|(i, v)| {
                    format!(
                        "Recent item {} · {} · {} ms · {}",
                        i + 1,
                        v["model_requested"].as_str().unwrap_or("?"),
                        v["elapsed_ms"],
                        v["outcome"].as_str().unwrap_or("?")
                    )
                })
                .collect::<Vec<_>>();
            if labels.is_empty() {
                crate::modal::info(keys, "Requests", "No request diagnostics recorded yet.");
                return;
            }
            while let Some(i) = crate::modal::choose(
                keys,
                "Requests",
                "Recent 100 requests · metadata only · Esc back",
                &labels,
            ) {
                crate::structured::view(
                    keys,
                    "Request · context and cache",
                    &serde_json::to_string_pretty(&rows[rows.len() - 1 - i]).unwrap_or_default(),
                );
            }
        }
        Err(e) => crate::modal::info(keys, "Requests", &e),
    }
}

/// Aggregate only the bounded recent request window; absent usage is unknown.
pub fn usage_summary(session: &Session) -> Result<serde_json::Value, String> {
    let rows = reports(&session.path)?;
    let (mut input, mut output, mut read, mut write) = (0u64, 0u64, 0u64, 0u64);
    let (mut known, mut unknown, mut priced) = (0usize, 0usize, 0usize);
    let mut cost = 0.0;
    let mut failures = 0;
    let mut invalidations = 0;
    for row in &rows {
        if let Some(usage) = row["usage"].as_object() {
            known += 1;
            input = input.saturating_add(
                usage
                    .get("input")
                    .and_then(serde_json::Value::as_u64)
                    .unwrap_or(0),
            );
            output = output.saturating_add(
                usage
                    .get("output")
                    .and_then(serde_json::Value::as_u64)
                    .unwrap_or(0),
            );
            read = read.saturating_add(
                usage
                    .get("cache_read")
                    .and_then(serde_json::Value::as_u64)
                    .unwrap_or(0),
            );
            write = write.saturating_add(
                usage
                    .get("cache_write")
                    .and_then(serde_json::Value::as_u64)
                    .unwrap_or(0),
            );
        } else {
            unknown += 1;
        }
        if let Some(value) = row["cost_usd"].as_f64() {
            cost += value;
            priced += 1;
        }
        if row["outcome"].as_str().is_some_and(|s| s != "completed") {
            failures += 1;
        }
        if row["context_delta"]["prefix_changed"] == true {
            invalidations += 1;
        }
    }
    let prompt = input.saturating_add(read).saturating_add(write);
    let teammates = crate::team::get(&session.id).map(|hub| hub.snapshot().iter().map(|info|serde_json::json!({"name":info.name,"status":info.status,"input":info.input,"output":info.output,"usage_known":info.usage_known,"estimated_tokens":info.estimated_tokens,"cost_usd":info.cost_usd,"cost_complete":info.cost_complete})).collect::<Vec<_>>()).unwrap_or_default();
    Ok(
        serde_json::json!({"session":session.id,"scope":"Recent request diagnostics only; includes cache warmer and correction requests when present. Not a lifetime session total.","requests":rows.len(),"requests_with_usage":known,"requests_without_usage":unknown,
        "reported_uncached_input":input,"reported_cache_read":read,"reported_cache_write":write,
        "reported_prompt_total":prompt,"reported_output":output,
        "reported_cache_hit_ratio":if prompt>0 {Some(read as f64/prompt as f64)} else {None},
        "known_cost_subtotal_usd":if priced>0 {Some(cost)} else {None},"cost_complete":priced==rows.len() && !rows.is_empty(),
        "non_completed_requests":failures,"observed_prefix_changes":invalidations,
        "fs_scan":crate::fs_scan::diagnostics(),
        "quota":null,"quota_note":"No authoritative provider quota is available from request usage.","teammates":teammates,
        "cache_note":"Prefix changes explain local invalidation boundaries, not a provider cache-miss cause. Missing usage is never assumed to be zero."}),
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn tool_child_environments_log_names_only_never_values() {
        let secret_value = format!("akia-never-logged-{}", std::process::id());
        let entries = vec![
            ("AWS_ACCESS_KEY_ID".to_string(), secret_value.clone()),
            (
                "DATABASE_URL".to_string(),
                "postgres://user:pw-secret@host/db".to_string(),
            ),
            ("PATH".to_string(), "/usr/bin:/bin".to_string()),
        ];
        note_tool_child_environment("call-env-names", entries);
        let stored =
            take_tool_child_environment("call-env-names").expect("the child environment was noted");
        let encoded = stored.to_string();
        assert!(
            !encoded.contains(&secret_value),
            "the access key value never reaches the row: {encoded}"
        );
        assert!(
            !encoded.contains("pw-secret"),
            "the database password never reaches the row: {encoded}"
        );
        assert!(
            encoded.contains("AWS_ACCESS_KEY_ID"),
            "variable names still log: {encoded}"
        );
    }

    #[test]
    fn bounded_optional_only_suppresses_missing_paths() {
        let root = std::env::temp_dir().join(format!(
            "gc-bounded-optional-{}-{}",
            std::process::id(),
            crate::loops::now()
        ));
        std::fs::create_dir_all(&root).unwrap();
        let missing = root.join("missing.json");
        assert!(bounded_optional(&missing, 16).unwrap().is_none());

        let regular = root.join("state.json");
        std::fs::write(&regular, b"{}").unwrap();
        assert_eq!(
            bounded_optional(&regular, 16).unwrap(),
            Some(b"{}".to_vec())
        );
        #[cfg(unix)]
        {
            let link = root.join("link.json");
            std::os::unix::fs::symlink(&regular, &link).unwrap();
            assert!(bounded_optional(&link, 16).is_err());
        }
        std::fs::remove_dir_all(root).unwrap();
    }
    #[test]
    fn allocation_changes_preserve_legacy_message_fingerprints() {
        use glass_mod_api::Message;
        let samples = [
            Message::User("界".into()),
            Message::Assistant("answer".into()),
            Message::System("instructions".into()),
            Message::ToolCall {
                id: "".into(),
                name: "read".into(),
                arguments: "{}".into(),
            },
            Message::ToolResult {
                call_id: "1".into(),
                name: "read".into(),
                body: "".into(),
            },
            Message::Image {
                media_type: "image/png".into(),
                data: "YQ==".into(),
            },
        ];
        for message in samples {
            let (tag, fields): (&str, Vec<&str>) = match &message {
                Message::User(text) => ("user", vec![text]),
                Message::Assistant(text) => ("assistant", vec![text]),
                Message::System(text) => ("system", vec![text]),
                Message::ToolCall {
                    id,
                    name,
                    arguments,
                } => ("call", vec![id, name, arguments]),
                Message::ToolResult {
                    call_id,
                    name,
                    body,
                } => ("result", vec![call_id, name, body]),
                Message::Image { media_type, data } => ("image", vec![media_type, data]),
                Message::ChatReasoning {
                    content,
                    assistant_hash,
                    ..
                } => (
                    "chat_reasoning",
                    vec![
                        content.as_deref().unwrap_or(""),
                        assistant_hash.as_deref().unwrap_or(""),
                    ],
                ),
            };
            let mut digest = ring::digest::Context::new(&ring::digest::SHA256);
            digest.update(tag.as_bytes());
            for field in fields {
                digest.update(&(field.len() as u64).to_le_bytes());
                digest.update(field.as_bytes());
            }
            let previous: String = digest
                .finish()
                .as_ref()
                .iter()
                .map(|byte| format!("{byte:02x}"))
                .collect();
            assert_eq!(message_hash(&message), previous);
        }
    }

    #[test]
    fn byte_tail_skips_partial_unicode_and_reports_byte_truncation() {
        let path =
            std::env::temp_dir().join(format!("gc-tail-unicode-{}.jsonl", std::process::id()));
        let mut bytes =
            serde_json::to_vec(&serde_json::json!({"long":"€".repeat(100_000)})).unwrap();
        bytes.extend_from_slice(b"\n{\"last\":true}\n");
        std::fs::write(&path, &bytes).unwrap();
        let (rows, complete) = tail_window(&path).unwrap();
        assert!(!complete);
        assert_eq!(rows, vec![serde_json::json!({"last":true})]);
        std::fs::write(&path, b"{\"first\":true}\n\xff\n{\"last\":true}\n").unwrap();
        assert_eq!(
            tail(&path).unwrap().len(),
            2,
            "corrupt UTF-8 must not hide later rows"
        );
        std::fs::remove_file(path).unwrap();
    }

    #[test]
    fn delta_tracks_changes_without_contents() {
        let messages = vec![glass_mod_api::Message::User("PRIVATE_MESSAGE".into())];
        let tools = vec![];
        let req = Request {
            model: "mock",
            system: "PRIVATE_SYSTEM",
            messages: &messages,
            tools: &tools,
            max_tokens: 10,
            reasoning: None,
        };
        let a = Snapshot::capture(&req);
        let mut b = a.clone();
        b.messages.push(hash(b"new"));
        let delta = b.delta(Some(&a));
        assert_eq!(delta["new_or_changed_messages"], 1);
        assert_eq!(delta["prefix_changed"], false);
        assert!(!serde_json::to_string(&a).unwrap().contains("PRIVATE"));
        b.model = "other".into();
        assert_eq!(b.delta(Some(&a))["model_changed"], true);
    }

    #[test]
    fn model_request_rows_redact_input_arguments_and_results_contextually() {
        let arguments = serde_json::json!({
            "action":"text",
            "text":"typed-secret",
            "x":0.5
        })
        .to_string();
        let call = logged_message(&glass_mod_api::Message::ToolCall {
            id: "call-1".into(),
            name: "desktop_input".into(),
            arguments,
        });
        let encoded = call.to_string();
        assert!(!encoded.contains("typed-secret"), "{encoded}");
        let arguments: serde_json::Value =
            serde_json::from_str(call["arguments"].as_str().unwrap()).unwrap();
        assert_eq!(arguments["action"], "text");
        assert_eq!(arguments["x"], serde_json::json!(0.5));
        assert!(arguments["text"]["redacted"].as_bool().unwrap());

        let result = logged_message(&glass_mod_api::Message::ToolResult {
            call_id: "call-1".into(),
            name: "desktop_input".into(),
            body: "could not type typed-secret".into(),
        });
        assert!(!result.to_string().contains("typed-secret"));
        assert!(result["body"].as_str().unwrap().contains("inputToolResult"));

        let ordinary = logged_message(&glass_mod_api::Message::ToolCall {
            id: "call-2".into(),
            name: "bash".into(),
            arguments: serde_json::json!({"command":"printf hello"}).to_string(),
        });
        assert!(
            ordinary["arguments"]
                .as_str()
                .unwrap()
                .contains("printf hello")
        );
    }

    #[test]
    fn existing_request_and_tool_journals_are_scrubbed_before_new_appends() {
        let dir =
            std::env::temp_dir().join(format!("gc-request-journal-scrub-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let session = dir.join("session.jsonl");
        let model_path = session.with_extension("model-requests.jsonl");
        let tool_path = session.with_extension("tool-calls.jsonl");
        std::fs::write(
            &model_path,
            concat!(
                "{\"kind\":\"model_request\",\"messages\":[{\"role\":\"assistant\",\"type\":\"tool_call\",\"name\":\"desktop_input\",\"arguments\":\"{\\\"action\\\":\\\"text\\\",\\\"text\\\":\\\"typed-secret\\\",\\\"x\\\":0.5}\"},{\"role\":\"user\",\"type\":\"tool_result\",\"name\":\"desktop_input\",\"body\":\"could not type typed-secret\"}]}\n",
                "{\"kind\":\"model_request\",\"messages\":[],\"estimated_tokens\":321,\"estimated_token_delta\":-12,\"maxTokens\":4096,\"usage\":{\"input_tokens\":12,\"output_tokens\":7,\"access_token\":\"access-secret\"}}\n",
                "not-json typed-secret\n"
            ),
        )
        .unwrap();
        std::fs::write(
            &tool_path,
            concat!(
                "{\"kind\":\"tool_call\",\"tool\":\"desktop_input\",\"arguments\":{\"action\":\"text\",\"text\":\"typed-secret\",\"target\":\"name=Password\"},\"result\":\"could not type typed-secret\"}\n",
                "{\"kind\":\"tool_call\",\"tool\":\"desktop_observe\",\"arguments\":{\"query\":\"Password\"},\"result\":\"field value typed-secret\"}\n"
            ),
        )
        .unwrap();

        append(
            &model_path,
            &serde_json::json!({"kind":"model_request","messages":[]}),
        )
        .unwrap();
        append(
            &tool_path,
            &serde_json::json!({"kind":"tool_call","tool":"bash","arguments":{"command":"printf hello"},"result":"hello"}),
        )
        .unwrap();

        let model_journal = std::fs::read_to_string(&model_path).unwrap();
        assert!(!model_journal.contains("typed-secret"), "{model_journal}");
        assert!(model_journal.contains("inputToolResult"), "{model_journal}");
        assert!(
            model_journal.contains("unreadable_diagnostic"),
            "{model_journal}"
        );
        let token_row = model_journal
            .lines()
            .filter_map(|line| serde_json::from_str::<serde_json::Value>(line).ok())
            .find(|row| row["estimated_tokens"].is_number())
            .expect("numeric token measurements survive journal scrubbing");
        assert_eq!(token_row["estimated_tokens"], 321);
        assert_eq!(token_row["estimated_token_delta"], -12);
        assert_eq!(token_row["maxTokens"], 4096);
        assert_eq!(token_row["usage"]["input_tokens"], 12);
        assert_eq!(token_row["usage"]["output_tokens"], 7);
        assert_eq!(token_row["usage"]["access_token"], "[redacted]");
        assert!(!model_journal.contains("access-secret"), "{model_journal}");
        let tool_journal = std::fs::read_to_string(&tool_path).unwrap();
        assert!(!tool_journal.contains("typed-secret"), "{tool_journal}");
        assert!(tool_journal.contains("name=Password"), "{tool_journal}");
        assert!(tool_journal.contains("inputToolResult"), "{tool_journal}");
        assert!(tool_journal.contains("surfaceToolResult"), "{tool_journal}");
        assert!(tool_journal.contains("printf hello"), "{tool_journal}");
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn request_and_tool_journals_write_redacted_input_rows_to_disk() {
        let dir =
            std::env::temp_dir().join(format!("gc-request-input-redaction-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let session = dir.join("session.jsonl");
        let arguments = serde_json::json!({
            "action":"text",
            "text":"typed-secret",
            "target":"name=Password"
        })
        .to_string();
        let messages = [
            glass_mod_api::Message::ToolCall {
                id: "call-1".into(),
                name: "desktop_input".into(),
                arguments: arguments.clone(),
            },
            glass_mod_api::Message::ToolResult {
                call_id: "call-1".into(),
                name: "desktop_input".into(),
                body: "could not type typed-secret".into(),
            },
        ];
        let request = Request {
            model: "mock",
            system: "system",
            messages: &messages,
            tools: &[],
            max_tokens: 128,
            reasoning: None,
        };
        log_full_request(&session, &request, "test", 1);
        let model_journal =
            std::fs::read_to_string(session.with_extension("model-requests.jsonl")).unwrap();
        assert!(!model_journal.contains("typed-secret"), "{model_journal}");
        assert!(model_journal.contains("name=Password"), "{model_journal}");
        assert!(model_journal.contains("lengthBytes"), "{model_journal}");

        let call = glass_mod_api::ToolCall {
            id: "call-1".into(),
            name: "desktop_input".into(),
            arguments,
        };
        let outcome = crate::tools::Outcome::err("could not type typed-secret");
        let result_bytes = outcome.body.len();
        log_tool_call(&session, "session", &dir, &call, &outcome, Some(7), None);
        let tool_journal =
            std::fs::read_to_string(session.with_extension("tool-calls.jsonl")).unwrap();
        assert!(!tool_journal.contains("typed-secret"), "{tool_journal}");
        let row: serde_json::Value =
            serde_json::from_str(tool_journal.lines().next().unwrap()).unwrap();
        assert_eq!(row["arguments"]["target"], "name=Password");
        assert!(row["arguments"]["text"]["redacted"].as_bool().unwrap());
        assert_eq!(row["result"]["kind"], "inputToolResult");
        assert_eq!(row["resultBytes"], serde_json::json!(result_bytes));
        assert_eq!(row["durationMs"], serde_json::json!(7));
        let _ = std::fs::remove_dir_all(dir);
    }
}
