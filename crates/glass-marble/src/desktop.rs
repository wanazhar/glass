use crate::tools::{ToolOutcome, ToolScope};
use glass_runtime_client::ToolDefinition;
use serde_json::{Value, json};
use std::collections::{HashMap, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::{
    Arc, Condvar, Mutex,
    atomic::{AtomicBool, Ordering},
};
use std::time::{Duration, Instant};

pub const DESKTOP_STATUS: &str = "glass.desktop.status";
pub const DESKTOP_SCREENSHOT: &str = "glass.desktop.screenshot";
pub const DESKTOP_OBSERVE: &str = "glass.desktop.observe";
pub const DESKTOP_ACT: &str = "glass.desktop.act";
pub const DESKTOP_INPUT: &str = "glass.desktop.input";
pub const DESKTOP_LAUNCH_APP: &str = "glass.desktop.launch_app";
pub const DESKTOP_WINDOWS: &str = "glass.desktop.windows";
pub const DESKTOP_WAIT: &str = "glass.desktop.wait";

pub const DESKTOP_TOOLS: &[&str] = &[
    DESKTOP_STATUS,
    DESKTOP_SCREENSHOT,
    DESKTOP_OBSERVE,
    DESKTOP_ACT,
    DESKTOP_INPUT,
    DESKTOP_LAUNCH_APP,
    DESKTOP_WINDOWS,
    DESKTOP_WAIT,
];

pub type DesktopSnapshot = (
    bool,
    Option<(String, String)>,
    Vec<String>,
    Option<(String, String)>,
);

const OWNER_IDLE: Duration = Duration::from_secs(60);
const MAX_DESKTOP_STREAM_VIEWERS: usize = 4;
const DESKTOP_STREAM_FRAME_TIMEOUT: Duration = Duration::from_millis(500);
const DESKTOP_STREAM_HEARTBEAT_TIMEOUTS: u8 = 2;
const MAX_OWNER_PASTE_BYTES: usize = 64 * 1024;
const OWNER_INPUT_TIMEOUT: Duration = Duration::from_secs(4);
pub(crate) const OWNER_CONTROL_HANDED_BACK: &str =
    "Owner control was handed back before input reached the desktop";
#[cfg(any(target_os = "linux", test))]
const MINIMUM_DESKTOP_AGENT_PROTOCOL: u64 = 3;

#[cfg(any(target_os = "linux", test))]
fn desktop_agent_protocol_is_current(status: &Value) -> bool {
    status["agentProtocol"].as_u64().unwrap_or(0) >= MINIMUM_DESKTOP_AGENT_PROTOCOL
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct Owner {
    marble: String,
    task: String,
    since: Instant,
}

#[derive(Debug, Default)]
struct ArbiterState {
    owner: Option<Owner>,
    queue: VecDeque<(String, String)>,
    user_holds_control: bool,
    /// Which owner-control transport took control, when one did. Explicit
    /// HTTP control has no transport token; realtime sessions use theirs so a
    /// disconnected viewer cannot pause agent control forever.
    user_control_owner: Option<String>,
    user_operations: usize,
    needs_user: Option<(String, String, String)>,
}

#[derive(Debug, Default)]
pub struct DesktopArbiter {
    state: Mutex<ArbiterState>,
}

fn socket_read_timeout_is_retryable(error: &std::io::Error) -> bool {
    matches!(
        error.kind(),
        std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut
    )
}

fn read_agent_response_line<R: std::io::BufRead>(
    reader: &mut std::io::Take<R>,
    response: &mut String,
    timeout_retries: usize,
) -> std::io::Result<()> {
    use std::io::BufRead;

    let mut timeouts = 0_usize;
    loop {
        match reader.read_line(response) {
            Ok(0) => {
                return Err(std::io::Error::new(
                    std::io::ErrorKind::UnexpectedEof,
                    "desktop agent closed the connection without a response",
                ));
            }
            Ok(_) => return Ok(()),
            Err(error)
                if socket_read_timeout_is_retryable(&error) && timeouts < timeout_retries =>
            {
                timeouts += 1;
            }
            Err(error) => return Err(error),
        }
    }
}

struct UserOperationGuard<'a> {
    arbiter: &'a DesktopArbiter,
}

impl Drop for UserOperationGuard<'_> {
    fn drop(&mut self) {
        let mut state = self
            .arbiter
            .state
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        state.user_operations = state.user_operations.saturating_sub(1);
        if state.user_operations == 0 && !state.user_holds_control {
            advance_queue(&mut state);
        }
    }
}

impl DesktopArbiter {
    pub fn request(&self, marble: &str, task: &str) -> bool {
        let mut state = self.state.lock().unwrap_or_else(|error| error.into_inner());
        expire_owner(&mut state);
        if state.user_holds_control || state.user_operations > 0 {
            enqueue(&mut state.queue, marble, task);
            return false;
        }
        if let Some(owner) = state
            .owner
            .as_mut()
            .filter(|owner| owner.marble == marble && owner.task == task)
        {
            owner.since = Instant::now();
            return true;
        }
        if state.owner.is_none() && state.queue.is_empty() {
            state.owner = Some(owner(marble, task));
            return true;
        }
        enqueue(&mut state.queue, marble, task);
        false
    }

    pub fn wait_for_turn(&self, marble: &str, task: &str, timeout: Duration) -> bool {
        if self.request(marble, task) {
            return true;
        }
        let deadline = Instant::now() + timeout;
        while Instant::now() < deadline {
            if self
                .owner()
                .as_ref()
                .is_some_and(|owner| owner.0 == marble && owner.1 == task)
            {
                return true;
            }
            std::thread::sleep(Duration::from_millis(50));
        }
        false
    }

    pub fn release(&self, marble: &str, task: &str) {
        let mut state = self.state.lock().unwrap_or_else(|error| error.into_inner());
        if state
            .owner
            .as_ref()
            .is_some_and(|owner| owner.marble == marble && owner.task == task)
        {
            state.owner = None;
            advance_queue(&mut state);
        }
    }

    pub fn take_control(&self) {
        self.take_control_inner(None);
    }

    pub fn take_control_for(&self, control_owner: &str) {
        self.take_control_inner(Some(control_owner));
    }

    fn take_control_inner(&self, control_owner: Option<&str>) {
        let mut state = self.state.lock().unwrap_or_else(|error| error.into_inner());
        state.user_holds_control = true;
        state.user_control_owner = control_owner.map(str::to_owned);
        state.owner = None;
        state.needs_user = None;
    }

    pub fn give_back(&self) {
        let mut state = self.state.lock().unwrap_or_else(|error| error.into_inner());
        state.user_holds_control = false;
        state.user_control_owner = None;
        state.needs_user = None;
        advance_queue(&mut state);
    }

    pub fn give_back_for(&self, control_owner: &str) -> bool {
        let mut state = self.state.lock().unwrap_or_else(|error| error.into_inner());
        if state.user_control_owner.as_deref() != Some(control_owner) {
            return false;
        }
        state.user_holds_control = false;
        state.user_control_owner = None;
        state.needs_user = None;
        advance_queue(&mut state);
        true
    }

    pub fn owner(&self) -> Option<(String, String)> {
        let mut state = self.state.lock().unwrap_or_else(|error| error.into_inner());
        expire_owner(&mut state);
        state
            .owner
            .as_ref()
            .map(|owner| (owner.marble.clone(), owner.task.clone()))
    }

    pub fn user_holds_control(&self) -> bool {
        self.state
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .user_holds_control
    }

    pub fn while_user_holds_control<T>(&self, operation: impl FnOnce() -> T) -> Option<T> {
        {
            let mut state = self.state.lock().unwrap_or_else(|error| error.into_inner());
            if !state.user_holds_control {
                return None;
            }
            state.user_operations = state.user_operations.saturating_add(1);
        }
        let _operation = UserOperationGuard { arbiter: self };
        Some(operation())
    }

    pub fn set_needs_user(&self, marble: &str, task: &str, reason: &str) {
        let mut state = self.state.lock().unwrap_or_else(|error| error.into_inner());
        state.needs_user = Some((marble.to_owned(), task.to_owned(), reason.to_owned()));
    }

    pub fn release_task(&self, task: &str) {
        let mut state = self.state.lock().unwrap_or_else(|error| error.into_inner());
        if state.owner.as_ref().is_some_and(|owner| owner.task == task) {
            state.owner = None;
            advance_queue(&mut state);
        }
        state.queue.retain(|(_, queued_task)| queued_task != task);
        if state
            .needs_user
            .as_ref()
            .is_some_and(|(_, owner_task, _)| owner_task == task)
        {
            state.needs_user = None;
        }
    }

    pub fn snapshot(&self) -> DesktopSnapshot {
        let mut state = self.state.lock().unwrap_or_else(|error| error.into_inner());
        expire_owner(&mut state);
        (
            state.user_holds_control,
            state
                .owner
                .as_ref()
                .map(|owner| (owner.marble.clone(), owner.task.clone())),
            state
                .queue
                .iter()
                .map(|(marble, _)| marble.clone())
                .collect(),
            state
                .needs_user
                .as_ref()
                .map(|(marble, _, reason)| (marble.clone(), reason.clone())),
        )
    }
}

fn owner(marble: &str, task: &str) -> Owner {
    Owner {
        marble: marble.to_owned(),
        task: task.to_owned(),
        since: Instant::now(),
    }
}

fn expire_owner(state: &mut ArbiterState) {
    if state
        .owner
        .as_ref()
        .is_some_and(|owner| owner.since.elapsed() >= OWNER_IDLE)
    {
        state.owner = None;
        advance_queue(state);
    }
}

fn enqueue(queue: &mut VecDeque<(String, String)>, marble: &str, task: &str) {
    let value = (marble.to_owned(), task.to_owned());
    if !queue.contains(&value) {
        queue.push_back(value);
    }
}

fn advance_queue(state: &mut ArbiterState) {
    if !state.user_holds_control && state.user_operations == 0 && state.owner.is_none() {
        state.owner = state
            .queue
            .pop_front()
            .map(|(marble, task)| owner(&marble, &task));
    }
}

#[derive(Debug, Default)]
struct DesktopStreamState {
    viewers: usize,
    sequence: u64,
    latest_frame: Option<Arc<Vec<u8>>>,
    capture_error: Option<String>,
    capture_running: bool,
}

#[derive(Debug, Default)]
struct DesktopStreamHub {
    state: Mutex<DesktopStreamState>,
    changed: Condvar,
}

#[derive(Clone, Debug)]
struct DesktopTargetMetadata {
    role: String,
    name: String,
}

impl DesktopTargetMetadata {
    fn label(&self) -> String {
        let role = self.role.trim();
        let name = self.name.trim();
        match (role.is_empty(), name.is_empty()) {
            (false, false) => format!("{role} \"{name}\""),
            (false, true) => role.to_owned(),
            (true, false) => format!("control \"{name}\""),
            (true, true) => String::new(),
        }
    }
}

#[derive(Debug)]
pub struct DesktopProxy {
    socket: PathBuf,
    pub arbiter: Arc<DesktopArbiter>,
    stream_hub: Arc<DesktopStreamHub>,
    launched_apps: Mutex<HashMap<String, Vec<String>>>,
    target_metadata: Mutex<HashMap<(String, u64, String), DesktopTargetMetadata>>,
    manager: Option<DesktopManager>,
    #[cfg_attr(not(target_os = "linux"), allow(dead_code))]
    ensure_lock: Mutex<()>,
    ensure_in_progress: AtomicBool,
    status_cache: Mutex<Option<Value>>,
    realtime_input_session: Mutex<Option<String>>,
    current_session_cache: Mutex<Option<String>>,
}

#[derive(Clone, Debug)]
struct DesktopManager {
    #[cfg_attr(not(target_os = "linux"), allow(dead_code))]
    core_binary: PathBuf,
    #[cfg_attr(not(target_os = "linux"), allow(dead_code))]
    workspace: PathBuf,
}

fn cache_observation_targets(
    cache: &mut HashMap<(String, u64, String), DesktopTargetMetadata>,
    value: &Value,
    inherited_session: Option<&str>,
    inherited_revision: Option<u64>,
) {
    let session_id = value
        .get("sessionId")
        .and_then(Value::as_str)
        .or(inherited_session);
    let revision = value
        .get("revision")
        .and_then(Value::as_u64)
        .or(inherited_revision);
    match value {
        Value::Object(object) => {
            if let (Some(session_id), Some(revision), Some(target_id)) = (
                session_id,
                revision,
                object.get("targetId").and_then(Value::as_str),
            ) && !target_id.is_empty()
            {
                cache.insert(
                    (session_id.to_owned(), revision, target_id.to_owned()),
                    DesktopTargetMetadata {
                        role: object
                            .get("role")
                            .and_then(Value::as_str)
                            .unwrap_or_default()
                            .to_owned(),
                        name: object
                            .get("name")
                            .and_then(Value::as_str)
                            .unwrap_or_default()
                            .to_owned(),
                    },
                );
            }
            for nested in object.values() {
                cache_observation_targets(cache, nested, session_id, revision);
            }
        }
        Value::Array(values) => {
            for nested in values {
                cache_observation_targets(cache, nested, session_id, revision);
            }
        }
        _ => {}
    }
}

fn compact_identity(value: &str) -> String {
    value
        .chars()
        .filter(|character| character.is_ascii_alphanumeric())
        .flat_map(char::to_lowercase)
        .collect()
}

fn identity_tokens(value: &str) -> std::collections::BTreeSet<String> {
    let mut tokens = std::collections::BTreeSet::new();
    for part in value.split(|character: char| !character.is_ascii_alphanumeric()) {
        let mut start = 0;
        let chars: Vec<(usize, char)> = part.char_indices().collect();
        for (index, (byte, character)) in chars.iter().enumerate() {
            let boundary =
                index > 0 && character.is_uppercase() && chars[index - 1].1.is_lowercase();
            if boundary {
                tokens.insert(part[start..*byte].to_ascii_lowercase());
                start = *byte;
            }
        }
        if start < part.len() {
            tokens.insert(part[start..].to_ascii_lowercase());
        }
    }
    tokens.retain(|token| {
        token.len() >= 2
            && !matches!(
                token.as_str(),
                "com" | "org" | "net" | "io" | "dev" | "app" | "desktop"
            )
    });
    tokens
}

fn expanded_launch_tokens(
    tokens: &std::collections::BTreeSet<String>,
) -> std::collections::BTreeSet<String> {
    let mut expanded = tokens.clone();
    let mut add = |values: &[&str]| {
        for value in values {
            expanded.insert((*value).to_owned());
        }
    };
    if tokens.contains("terminal") {
        add(&[
            "terminal",
            "xfce4",
            "xterm",
            "ghostty",
            "konsole",
            "alacritty",
            "kitty",
            "wezterm",
        ]);
    }
    if tokens.contains("text") || tokens.contains("editor") {
        add(&["text", "editor", "texteditor", "gedit", "mousepad", "kate"]);
    }
    if tokens.contains("chromium") || tokens.contains("chrome") {
        add(&["chromium", "chrome", "google"]);
    }
    if tokens.contains("browser") {
        add(&["browser", "firefox", "chromium", "chrome"]);
    }
    if tokens.contains("files") || tokens.contains("file") || tokens.contains("manager") {
        add(&["files", "file", "manager", "nautilus", "thunar", "dolphin"]);
    }
    expanded
}

fn choose_launch_entry(entries: &[(String, String)], query: &str) -> Option<String> {
    let query = query.trim();
    if query.is_empty() {
        return None;
    }
    let query_lower = query.to_ascii_lowercase();
    let query_compact = compact_identity(query);
    let query_tokens = identity_tokens(query);
    let expanded_query = expanded_launch_tokens(&query_tokens);
    let mut best: Option<(u8, usize, String)> = None;
    for (id, name) in entries {
        let id_plain = id.strip_suffix(".desktop").unwrap_or(id);
        let id_lower = id_plain.to_ascii_lowercase();
        let name_lower = name.to_ascii_lowercase();
        let compact = compact_identity(&format!("{id_plain} {name}"));
        let candidate_tokens = identity_tokens(&format!("{id_plain} {name}"));
        let overlap = expanded_query.intersection(&candidate_tokens).count();
        let score = if id_lower == query_lower || name_lower == query_lower {
            0
        } else if !query_compact.is_empty() && compact == query_compact {
            1
        } else if !name_lower.is_empty()
            && (name_lower.contains(&query_lower) || query_lower.contains(&name_lower))
        {
            2
        } else if !query_compact.is_empty()
            && (compact.contains(&query_compact) || query_compact.contains(&compact))
        {
            3
        } else if !query_tokens.is_empty() && query_tokens.is_subset(&candidate_tokens) {
            4
        } else if overlap > 0 {
            5
        } else {
            continue;
        };
        let key = (score, usize::MAX - overlap, id_plain.to_owned());
        if best.as_ref().is_none_or(|current| key < *current) {
            best = Some(key);
        }
    }
    best.map(|(_, _, id)| id)
}

fn compact_owner_key(key: &str) -> String {
    key.chars()
        .filter(|character| character.is_ascii_alphanumeric())
        .flat_map(char::to_lowercase)
        .collect()
}

fn canonical_owner_key(key: &str) -> Option<String> {
    let compact = compact_owner_key(key);
    if key.len() == 1 && key.as_bytes()[0].is_ascii_alphanumeric() {
        return Some(compact);
    }
    Some(
        match compact.as_str() {
            "enter" | "return" => "return",
            "escape" | "esc" => "escape",
            "tab" => "tab",
            "backspace" => "backspace",
            "delete" | "del" => "delete",
            "home" => "home",
            "end" => "end",
            "pageup" => "pageup",
            "pagedown" => "pagedown",
            "arrowup" | "up" => "up",
            "arrowdown" | "down" => "down",
            "arrowleft" | "left" => "left",
            "arrowright" | "right" => "right",
            "shift" | "shiftl" => "shiftl",
            "shiftr" => "shiftr",
            "control" | "ctrl" | "controll" => "controll",
            "controlr" | "ctrlr" => "controlr",
            "alt" | "option" | "altl" => "altl",
            "altr" | "optionr" => "altr",
            "meta" | "super" | "cmd" | "command" | "superl" => "superl",
            "metar" | "superr" | "cmdr" | "commandr" => "superr",
            "space" | "spacebar" => "space",
            "f1" => "f1",
            "f2" => "f2",
            "f3" => "f3",
            "f4" => "f4",
            "f5" => "f5",
            "f6" => "f6",
            "f7" => "f7",
            "f8" => "f8",
            "f9" => "f9",
            "f10" => "f10",
            "f11" => "f11",
            "f12" => "f12",
            _ => return None,
        }
        .to_owned(),
    )
}

fn owner_key_valid(key: &str) -> bool {
    canonical_owner_key(key).is_some()
}

/// Validate the narrow owner-input shape accepted outside the model approval
/// path. This deliberately admits only input the Core XTest layer implements;
/// no shell, clipboard-read, file, or free-form desktop operation can be
/// smuggled through the owner channel.
pub(crate) fn validate_desktop_input(value: &Value) -> Result<(), String> {
    let object = value
        .as_object()
        .ok_or_else(|| "input must be an object".to_string())?;
    let action = value["action"]
        .as_str()
        .ok_or_else(|| "action must be a string".to_string())?;
    let allowed_fields: &[&str] = match action {
        "pointer-move" => &["action", "x", "y"],
        "pointer-click" | "pointer-double-click" | "pointer-triple-click" => {
            &["action", "x", "y", "button"]
        }
        "pointer-button" => &["action", "x", "y", "button", "pressed"],
        "pointer-drag" => &["action", "x", "y", "toX", "toY"],
        "scroll" => &["action", "x", "y", "deltaX", "deltaY"],
        "key" => &["action", "key", "pressed"],
        "key-tap" => &["action", "key"],
        "key-chord" => &["action", "keys"],
        "text" => &["action", "text"],
        _ => return Err("unsupported desktop input action".into()),
    };
    if object
        .keys()
        .any(|field| !allowed_fields.contains(&field.as_str()))
    {
        return Err("input contains a field not used by its action".into());
    }
    let coordinate = |key: &str, optional: bool| -> Result<(), String> {
        match value.get(key).and_then(Value::as_f64) {
            Some(number) if number.is_finite() && (0.0..=1.0).contains(&number) => Ok(()),
            None if optional => Ok(()),
            _ => Err(format!("{key} must be between 0 and 1")),
        }
    };
    let button = |required: bool| -> Result<(), String> {
        if matches!(value["button"].as_str(), Some("left" | "middle" | "right"))
            || (!required && value.get("button").is_none())
        {
            Ok(())
        } else {
            Err("button must be left, middle or right".into())
        }
    };
    match action {
        "pointer-move" => {
            coordinate("x", false)?;
            coordinate("y", false)?;
        }
        "pointer-click" | "pointer-double-click" | "pointer-triple-click" => {
            coordinate("x", false)?;
            coordinate("y", false)?;
            button(false)?;
        }
        "pointer-button" => {
            coordinate("x", true)?;
            coordinate("y", true)?;
            if value.get("x").is_some() != value.get("y").is_some() {
                return Err("x and y must be supplied together".into());
            }
            button(true)?;
            if value["pressed"].as_bool().is_none() {
                return Err("pressed must be a boolean".into());
            }
        }
        "pointer-drag" => {
            coordinate("x", false)?;
            coordinate("y", false)?;
            coordinate("toX", false)?;
            coordinate("toY", false)?;
        }
        "scroll" => {
            coordinate("x", false)?;
            coordinate("y", false)?;
            let mut has_delta = false;
            for key in ["deltaX", "deltaY"] {
                if let Some(raw) = value.get(key) {
                    let valid = raw.as_f64().is_some_and(|delta| {
                        delta.is_finite() && (-800.0..=800.0).contains(&delta)
                    });
                    if !valid {
                        return Err(format!("{key} must be between -800 and 800"));
                    }
                    has_delta = true;
                }
            }
            if !has_delta {
                return Err("scroll needs deltaX or deltaY".into());
            }
        }
        "key" => {
            if value["key"]
                .as_str()
                .is_none_or(|key| !owner_key_valid(key))
                || value["pressed"].as_bool().is_none()
            {
                return Err("key and pressed are required".into());
            }
        }
        "key-tap" => {
            if value["key"]
                .as_str()
                .is_none_or(|key| !owner_key_valid(key))
            {
                return Err("key is invalid".into());
            }
        }
        "key-chord" => {
            let Some(keys) = value["keys"].as_array() else {
                return Err("keys must contain two to four valid keys".into());
            };
            if !(2..=4).contains(&keys.len()) {
                return Err("keys must contain two to four valid keys".into());
            }
            let mut seen = Vec::with_capacity(keys.len());
            for (index, value) in keys.iter().enumerate() {
                let Some(key) = value.as_str().filter(|key| owner_key_valid(key)) else {
                    return Err("keys must contain two to four valid keys".into());
                };
                let canonical = canonical_owner_key(key)
                    .ok_or_else(|| "keys must contain two to four valid keys".to_string())?;
                let modifier = matches!(
                    canonical.as_str(),
                    "controll"
                        | "controlr"
                        | "altl"
                        | "altr"
                        | "shiftl"
                        | "shiftr"
                        | "superl"
                        | "superr"
                );
                if modifier != (index + 1 < keys.len()) {
                    return Err("key chord must list modifiers first and one key last".into());
                }
                if seen.contains(&canonical) {
                    return Err("key chord cannot repeat a key".into());
                }
                seen.push(canonical);
            }
        }
        "text" => {
            if value["text"].as_str().is_none_or(|text| {
                text.len() > 512
                    || text.chars().any(|character| {
                        character.is_control() && !matches!(character, '\n' | '\t')
                    })
            }) {
                return Err("text must be at most 512 bytes with no control characters".into());
            }
        }
        _ => return Err("unsupported desktop input action".into()),
    }
    Ok(())
}

pub(crate) fn normalize_owner_paste(text: &str) -> Result<String, String> {
    // Web and cross-platform clipboards commonly carry CRLF. X11 text
    // selections use LF, so normalize line endings while preserving every
    // other printable Unicode character exactly as copied.
    let normalized = text.replace("\r\n", "\n").replace('\r', "\n");
    if normalized.is_empty() {
        return Err("paste needs non-empty text".into());
    }
    if normalized.len() > MAX_OWNER_PASTE_BYTES {
        return Err(format!(
            "text is limited to {MAX_OWNER_PASTE_BYTES} UTF-8 bytes"
        ));
    }
    if normalized
        .chars()
        .any(|character| character.is_control() && !matches!(character, '\n' | '\t'))
    {
        return Err("text may contain newline and tab but no other control characters".into());
    }
    Ok(normalized)
}

pub(crate) fn desktop_input_for_session(mut input: Value, session_id: &str) -> Value {
    if let Some(object) = input.as_object_mut() {
        object.insert("sessionId".into(), json!(session_id));
    }
    input
}

pub(crate) fn desktop_input_for_realtime_session(input: Value, session_id: &str) -> Value {
    let mut input = desktop_input_for_session(input, session_id);
    if let Some(object) = input.as_object_mut() {
        // A human watching the realtime stream does not need the agent input
        // path's subprocess-heavy focus audit for every key. XTest already
        // delivers owner input to the desktop's actual focused window.
        object.insert("verifyFocus".into(), json!(false));
    }
    input
}

/// Errors Core can only produce before owner input reaches XTest. Retrying
/// those once after a desktop replacement is safe; transport timeouts and
/// display/injection errors are deliberately excluded because repeating them
/// could duplicate a click or key that was already delivered.
fn owner_input_error_is_before_injection(error: &str) -> bool {
    matches!(
        error,
        "The managed desktop session changed; call desktop_status and observe again"
            | "No managed desktop session is running"
            | "Desktop state unavailable"
    ) || error.starts_with("Desktop agent unavailable:")
}

fn normalize_input_action(value: &mut Value) -> Result<(), String> {
    let Some(object) = value.as_object_mut() else {
        return Err("input action must be an object".into());
    };
    let mut action = object
        .get("action")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_ascii_lowercase();
    if action.is_empty() {
        action = if object.get("keys").is_some() {
            "key-chord".into()
        } else if object.get("key").is_some() {
            "key-tap".into()
        } else if object.get("text").is_some() {
            "text".into()
        } else {
            return Err("input step needs an action".into());
        };
    }
    let compressed = action
        .chars()
        .filter(|character| character.is_ascii_alphanumeric())
        .collect::<String>();
    let canonical = match compressed.as_str() {
        "click" | "tap" | "pointerclick" => "pointer-click",
        "doubleclick" | "pointerdoubleclick" => "pointer-double-click",
        "tripleclick" | "pointertripleclick" => "pointer-triple-click",
        "move" | "pointermove" => "pointer-move",
        "drag" | "pointerdrag" => "pointer-drag",
        "type" => "text",
        "press" | "keypress" | "keytap" => "key-tap",
        "chord" | "keychord" => "key-chord",
        "key" if object.get("pressed").is_none() => "key-tap",
        "pointerbutton" => "pointer-button",
        "key" => "key",
        "text" => "text",
        "paste" => "paste",
        "scroll" => "scroll",
        _ => return Err(format!("unsupported input action {action:?}")),
    };
    object.remove("verifyFocus");
    object.insert("action".into(), json!(canonical));
    Ok(())
}

impl DesktopProxy {
    pub fn ensure_background(self: &Arc<Self>) {
        if self.manager.is_none() {
            return;
        }
        if self.ensure_in_progress.swap(true, Ordering::AcqRel) {
            return;
        }
        let proxy = Arc::clone(self);
        std::thread::spawn(move || {
            let _ = proxy.ensure_ready();
            proxy.ensure_in_progress.store(false, Ordering::Release);
        });
    }

    pub fn ensure_ready(&self) -> Result<(), String> {
        self.ensure_ready_session().map(drop)
    }

    fn ensure_ready_session(&self) -> Result<String, String> {
        #[cfg(not(target_os = "linux"))]
        {
            Err("No desktop on this host".into())
        }
        #[cfg(target_os = "linux")]
        {
            let Some(manager) = self.manager.clone() else {
                return Err("Desktop automation is not configured on this host".into());
            };
            let ready_session = |status: &Value| {
                status["sessionId"]
                    .as_str()
                    .filter(|session_id| !session_id.is_empty())
                    .map(str::to_owned)
            };
            let _ensure = self
                .ensure_lock
                .lock()
                .unwrap_or_else(|error| error.into_inner());
            match self.call("status", json!({})) {
                Ok(status) if self.agent_is_current(&status, &manager) => {
                    if let Some(session_id) = ready_session(&status) {
                        return Ok(session_id);
                    }
                }
                Ok(_) | Err(_) => self.replace_agent(&manager)?,
            }
            let deadline = Instant::now() + Duration::from_secs(90);
            let mut launch_requested = false;
            let mut last_error = None;
            while Instant::now() < deadline {
                match self.call("status", json!({})) {
                    Ok(status) => {
                        if !self.agent_is_current(&status, &manager) {
                            return Err(
                                "The managed desktop agent is incompatible with realtime desktop control"
                                    .into(),
                            );
                        }
                        if let Some(session_id) = ready_session(&status) {
                            return Ok(session_id);
                        }
                        if status["starting"].as_bool() != Some(true) && !launch_requested {
                            match self.call(
                                "start_selected",
                                json!({"environment":"gnome","lifecycle":"reusable"}),
                            ) {
                                Ok(_) => {}
                                Err(error) => {
                                    let still_starting = error.contains("already running")
                                        || error.contains("still starting")
                                        || self.call("status", json!({})).is_ok_and(|status| {
                                            status["starting"].as_bool() == Some(true)
                                        });
                                    if !still_starting {
                                        return Err(format!(
                                            "The managed desktop could not start automatically: {error}"
                                        ));
                                    }
                                    last_error = Some(error);
                                }
                            }
                            launch_requested = true;
                        }
                    }
                    Err(error) => last_error = Some(error),
                }
                std::thread::sleep(Duration::from_millis(150));
            }
            Err(format!(
                "The managed desktop did not become ready{}",
                last_error
                    .map(|error| format!(": {error}"))
                    .unwrap_or_default()
            ))
        }
    }

    #[cfg(target_os = "linux")]
    fn agent_is_current(&self, status: &Value, manager: &DesktopManager) -> bool {
        if !desktop_agent_protocol_is_current(status) {
            return false;
        }
        let Some(pid) = status["agentPid"].as_u64().filter(|pid| *pid > 0) else {
            return false;
        };
        // A general Connect daemon may be built with a different size profile
        // from Marble's embedded engine even when both come from one source
        // revision; protocol compatibility is the version boundary there.
        // Marble-managed private agents, by contrast, must be replaced after
        // the exact manager binary is updated.
        if !process_is_private_desktop_agent(pid as u32) {
            return true;
        }
        process_matches_binary(pid as u32, &manager.core_binary)
    }

    #[cfg(target_os = "linux")]
    fn replace_agent(&self, manager: &DesktopManager) -> Result<(), String> {
        if let Some((pid, started)) = desktop_socket_peer(&self.socket) {
            terminate_process(pid, started);
        }
        match self.spawn_agent(manager) {
            Ok(()) => Ok(()),
            Err(error) => {
                if let Ok(status) = self.call("status", json!({}))
                    && self.agent_is_current(&status, manager)
                {
                    return Ok(());
                }
                Err(error)
            }
        }
    }

    #[cfg(target_os = "linux")]
    fn spawn_agent(&self, manager: &DesktopManager) -> Result<(), String> {
        use std::os::unix::fs::OpenOptionsExt;
        use std::os::unix::process::CommandExt;
        let Some(directory) = self.socket.parent() else {
            return Err("Desktop agent socket path is invalid".into());
        };
        std::fs::create_dir_all(directory)
            .map_err(|error| format!("Creating desktop agent directory: {error}"))?;
        let log_path = directory.join("desktop-agent.log");
        let mut options = std::fs::OpenOptions::new();
        options
            .create(true)
            .append(true)
            .mode(0o600)
            .custom_flags(libc::O_NOFOLLOW | libc::O_CLOEXEC);
        let stderr = options
            .open(&log_path)
            .map_err(|error| format!("Opening desktop agent log: {error}"))?;
        let stdout = stderr
            .try_clone()
            .map_err(|error| format!("Opening desktop agent log: {error}"))?;
        let mut command = std::process::Command::new(&manager.core_binary);
        command
            .arg("connect")
            .arg("_desktop-agent")
            .arg(&manager.workspace)
            .arg(&self.socket)
            .stdin(std::process::Stdio::null())
            .stdout(stdout)
            .stderr(stderr);
        unsafe {
            command.pre_exec(|| {
                if libc::setsid() < 0 {
                    return Err(std::io::Error::last_os_error());
                }
                Ok(())
            });
        }
        let mut child = command
            .spawn()
            .map_err(|error| format!("Starting the desktop agent: {error}"))?;
        let deadline = Instant::now() + Duration::from_secs(10);
        while Instant::now() < deadline {
            if let Some(status) = child
                .try_wait()
                .map_err(|error| format!("Checking the desktop agent: {error}"))?
            {
                return Err(format!(
                    "The desktop agent exited during startup ({status}){}",
                    desktop_agent_log_tail(&log_path)
                ));
            }
            if self
                .call("status", json!({}))
                .is_ok_and(|status| self.agent_is_current(&status, manager))
            {
                std::thread::spawn(move || {
                    let _ = child.wait();
                });
                return Ok(());
            }
            std::thread::sleep(Duration::from_millis(100));
        }
        let _ = child.kill();
        let _ = child.wait();
        Err("The desktop agent did not answer its socket".into())
    }

    fn remember_observation_targets(&self, value: &Value) {
        let mut cache = self
            .target_metadata
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        // Revisions make old entries useless quickly. A hard bound keeps one
        // long-running host from accumulating accessibility labels forever.
        if cache.len() >= 2048 {
            cache.clear();
        }
        cache_observation_targets(&mut cache, value, None, None);
    }

    /// Human-readable accessibility identity for one fresh target. Approval
    /// classification uses this before an act runs; the act itself remains
    /// revision-bound inside the desktop manager.
    pub(crate) fn target_label(
        &self,
        session_id: &str,
        revision: u64,
        target_id: &str,
    ) -> Option<String> {
        self.target_metadata
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .get(&(session_id.to_owned(), revision, target_id.to_owned()))
            .map(DesktopTargetMetadata::label)
            .filter(|label| !label.is_empty())
    }

    /// Inject one already schema-checked owner input outside the model and
    /// approval pipeline. Taking control is deliberate: the first owner touch
    /// pauses queued agent input until the owner explicitly hands control back.
    pub(crate) fn owner_input(&self, input: Value, control_owner: &str) -> Result<Value, String> {
        validate_desktop_input(&input)?;
        self.arbiter.take_control_for(control_owner);
        let result = self.inject_owner_input(input, true);
        match result {
            Err(error) => {
                if error == "desktop session is unavailable" {
                    self.arbiter.give_back_for(control_owner);
                }
                Err(error)
            }
            Ok(value) => Ok(value),
        }
    }

    /// Inject owner input from the explicit HTTP fallback while keeping Core's
    /// normal focus verification. Unlike realtime input, this path requires the
    /// caller to hold user control already; it must not silently take control.
    pub(crate) fn owner_input_with_focus_verification(
        &self,
        input: Value,
    ) -> Result<Value, String> {
        validate_desktop_input(&input)?;
        self.inject_owner_input(input, false)
    }

    fn inject_owner_input(&self, input: Value, realtime: bool) -> Result<Value, String> {
        let mut retry_pre_injection_error = true;
        loop {
            let Some(session_id) = self.realtime_session_id_timed(Duration::from_millis(500))
            else {
                return Err("desktop session is unavailable".into());
            };
            let input = if realtime {
                desktop_input_for_realtime_session(input.clone(), &session_id)
            } else {
                desktop_input_for_session(input.clone(), &session_id)
            };
            let result = self
                .arbiter
                .while_user_holds_control(|| {
                    self.request_timed("owner-input", input, OWNER_INPUT_TIMEOUT)
                })
                .ok_or_else(|| String::from(OWNER_CONTROL_HANDED_BACK))?;
            match result {
                Ok(value) => return Ok(value),
                Err(error) => {
                    self.invalidate_realtime_input_session(&session_id);
                    if retry_pre_injection_error && owner_input_error_is_before_injection(&error) {
                        retry_pre_injection_error = false;
                        continue;
                    }
                    return Err(error);
                }
            }
        }
    }

    /// Paste owner clipboard text through the desktop clipboard and the paste
    /// shortcut appropriate for the focused application. The text itself is
    /// never written to diagnostics; only Core's bounded clipboard validation
    /// sees it before X11 ownership transfer.
    pub(crate) fn owner_paste(&self, text: &str, control_owner: &str) -> Result<Value, String> {
        let text = normalize_owner_paste(text)?;
        self.arbiter.take_control_for(control_owner);
        let Some(session_id) = self.current_session_id_timed(Duration::from_millis(500)) else {
            self.arbiter.give_back_for(control_owner);
            return Err("desktop session is unavailable".into());
        };
        *self
            .realtime_input_session
            .lock()
            .unwrap_or_else(|error| error.into_inner()) = Some(session_id.clone());
        let result = self
            .arbiter
            .while_user_holds_control(|| {
                self.paste_text(&session_id, &text, None, None, false, true)
            })
            .ok_or_else(|| {
                String::from("Owner control was handed back before paste reached the desktop")
            })?;
        if result.is_err() {
            self.invalidate_realtime_input_session(&session_id);
        }
        result
    }

    pub(crate) fn focused_app(&self) -> Option<String> {
        let status = self.call("status", json!({})).ok()?;
        if let Some(app) = focused_app_from_status(&status) {
            return Some(app);
        }
        let session_id = status["sessionId"].as_str()?;
        let windows = self
            .call("windows", json!({"action":"list","sessionId":session_id}))
            .ok()?;
        focused_app_from_status(&windows)
    }

    fn focused_app_timed(&self, timeout: Duration) -> Option<String> {
        let status = self.request_timed("status", json!({}), timeout).ok()?;
        if let Some(app) = focused_app_from_status(&status) {
            return Some(app);
        }
        let session_id = status["sessionId"].as_str()?;
        let windows = self
            .request_timed(
                "windows",
                json!({"action":"list","sessionId":session_id}),
                timeout,
            )
            .ok()?;
        focused_app_from_status(&windows)
    }

    /// Validate a launch id before an approval card is created. The desktop
    /// agent already knows the installed catalogue, so the model gets the
    /// same corrective answer here that a launch would have produced later.
    pub(crate) fn validate_launch_entry(&self, entry_id: &str) -> Result<(), String> {
        self.ensure_ready()?;
        let session_id = self.current_session_id()?;
        let listed = self.call(
            "launch_app",
            json!({"action":"list","sessionId":session_id}),
        )?;
        let entries = listed["applications"]
            .as_array()
            .cloned()
            .unwrap_or_default();
        let normalized = entry_id.strip_suffix(".desktop").unwrap_or(entry_id);
        if entries.iter().any(|entry| {
            entry["desktopEntryId"].as_str() == Some(normalized)
                || entry["desktopEntryId"].as_str() == Some(entry_id)
        }) {
            return Ok(());
        }
        let attempted = normalized.to_lowercase();
        let mut scored = entries
            .iter()
            .filter_map(|entry| entry["desktopEntryId"].as_str())
            .map(|id| {
                let lower = id.to_lowercase();
                let score = if lower == attempted {
                    0
                } else if lower.contains(&attempted) || attempted.contains(&lower) {
                    1
                } else if lower
                    .split(['.', '-', '_'])
                    .any(|part| !part.is_empty() && attempted.contains(part))
                {
                    2
                } else {
                    3
                };
                (score, id)
            })
            .collect::<Vec<_>>();
        scored.sort_unstable();
        let mut ids = scored
            .iter()
            .filter(|(score, _)| *score < 3)
            .take(5)
            .map(|(_, id)| *id)
            .collect::<Vec<_>>();
        let label = if ids.is_empty() {
            ids = scored.iter().take(5).map(|(_, id)| *id).collect::<Vec<_>>();
            "Available installed IDs"
        } else {
            "Available matching IDs"
        };
        if ids.is_empty() {
            return Err(
                "desktopEntryId must name an installed visible application; no visible application IDs were found."
                    .into(),
            );
        }
        Err(format!(
            "desktopEntryId must name an installed visible application. {label}: {} (.desktop suffix optional).",
            ids.join(", ")
        ))
    }

    fn remember_launched_app(&self, task_id: &str, ids: Vec<String>) {
        if task_id.is_empty() {
            return;
        }
        let mut launches = self
            .launched_apps
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        // Completed tasks normally release their rows. Bound the abnormal
        // leftover path as well so a host that never releases a task cannot
        // grow this approval-identity map forever.
        if launches.len() >= 256 && !launches.contains_key(task_id) {
            launches.clear();
        }
        let known = launches.entry(task_id.to_owned()).or_default();
        for id in ids {
            if !id.trim().is_empty()
                && !known.iter().any(|existing| existing == &id)
                && known.len() < 16
            {
                known.push(id);
            }
        }
    }

    /// Whether this same turn already launched the application it now wants to
    /// drive. The desktop entry id, launcher alias and WM_CLASS spellings are
    /// compared as one application identity.
    pub(crate) fn launched_in_task(&self, task_id: &str, app: &str) -> bool {
        !app.trim().is_empty()
            && self
                .launched_apps
                .lock()
                .unwrap_or_else(|error| error.into_inner())
                .get(task_id)
                .is_some_and(|ids| {
                    ids.iter()
                        .any(|launched| crate::control::same_desktop_app(launched, app))
                })
    }

    pub fn new(socket: PathBuf) -> Self {
        Self {
            socket,
            arbiter: Arc::new(DesktopArbiter::default()),
            stream_hub: Arc::new(DesktopStreamHub::default()),
            launched_apps: Mutex::new(HashMap::new()),
            target_metadata: Mutex::new(HashMap::new()),
            manager: None,
            ensure_lock: Mutex::new(()),
            ensure_in_progress: AtomicBool::new(false),
            status_cache: Mutex::new(None),
            realtime_input_session: Mutex::new(None),
            current_session_cache: Mutex::new(None),
        }
    }

    pub fn with_manager(mut self, core_binary: PathBuf, workspace: PathBuf) -> Self {
        self.manager = Some(DesktopManager {
            core_binary,
            workspace,
        });
        self
    }

    pub fn definitions() -> Vec<ToolDefinition> {
        let entries = [
            (
                DESKTOP_STATUS,
                "Read the current host desktop status.",
                json!({"type":"object","properties":{},"additionalProperties":false}),
            ),
            (
                DESKTOP_SCREENSHOT,
                "Capture the current desktop frame.",
                json!({"type":"object","properties":{"sessionId":{"type":"string"},"attach":{"type":"boolean"}},"additionalProperties":false}),
            ),
            (
                DESKTOP_OBSERVE,
                "Read visible desktop controls and text.",
                json!({"type":"object","properties":{"sessionId":{"type":"string"},"query":{"type":"string"}},"additionalProperties":false}),
            ),
            (
                DESKTOP_ACT,
                "Act on a visible desktop control.",
                json!({"type":"object","properties":{"sessionId":{"type":"string"},"revision":{"type":"integer","minimum":1},"targetId":{"type":"string"},"action":{"type":"string","enum":["click","focus","set_text"]},"text":{"type":"string"},"app":{"type":"string"}},"required":["revision","targetId","action"],"additionalProperties":false}),
            ),
            (
                DESKTOP_INPUT,
                "Send one input event, or an ordered batch of click/text/key steps, to the desktop.",
                json!({"type":"object","properties":{"sessionId":{"type":"string"},"action":{"type":"string","enum":["pointer-move","pointer-button","pointer-click","pointer-double-click","pointer-triple-click","pointer-drag","key","key-tap","key-chord","text","paste","scroll","click","type","press"]},"steps":{"type":"array","maxItems":32,"items":{"type":"object","properties":{"action":{"type":"string"},"x":{"type":"number","minimum":0,"maximum":1},"y":{"type":"number","minimum":0,"maximum":1},"toX":{"type":"number","minimum":0,"maximum":1},"toY":{"type":"number","minimum":0,"maximum":1},"button":{"type":"string","enum":["left","middle","right"]},"pressed":{"type":"boolean"},"key":{"type":"string"},"keys":{"type":"array","items":{"type":"string"}},"text":{"type":"string"},"deltaX":{"type":"number","minimum":-800,"maximum":800},"deltaY":{"type":"number","minimum":-800,"maximum":800},"app":{"type":"string"}},"additionalProperties":false}},"actions":{"type":"array","maxItems":32,"items":{"type":"object"}},"x":{"type":"number","minimum":0,"maximum":1},"y":{"type":"number","minimum":0,"maximum":1},"toX":{"type":"number","minimum":0,"maximum":1},"toY":{"type":"number","minimum":0,"maximum":1},"button":{"type":"string","enum":["left","middle","right"]},"pressed":{"type":"boolean"},"key":{"type":"string"},"keys":{"type":"array","items":{"type":"string"}},"text":{"type":"string"},"deltaX":{"type":"number","minimum":-800,"maximum":800},"deltaY":{"type":"number","minimum":-800,"maximum":800},"app":{"type":"string"},"thenScreenshot":{"type":"boolean"},"attach":{"type":"boolean"}},"additionalProperties":false}),
            ),
            (
                DESKTOP_LAUNCH_APP,
                "Launch an installed desktop application by plain name or exact id, list applications, or launch a command in the desktop.",
                json!({"type":"object","properties":{"action":{"type":"string","enum":["list","launch"]},"sessionId":{"type":"string"},"app":{"type":"string","description":"Plain application name such as text editor, terminal, or chromium."},"desktopEntryId":{"type":"string"},"command":{"type":"string","maxLength":2048},"attach":{"type":"boolean"}},"additionalProperties":false}),
            ),
            (
                DESKTOP_WINDOWS,
                "List visible desktop windows.",
                json!({"type":"object","properties":{"sessionId":{"type":"string"}},"additionalProperties":false}),
            ),
            (
                DESKTOP_WAIT,
                "Wait for a desktop frame to change.",
                json!({"type":"object","properties":{"sessionId":{"type":"string"},"timeoutMs":{"type":"integer"}},"additionalProperties":false}),
            ),
        ];
        entries
            .into_iter()
            .map(|(name, description, input_schema)| ToolDefinition {
                name: name.into(),
                description: description.into(),
                input_schema,
            })
            .collect()
    }

    pub fn execute(
        &self,
        marble: &str,
        scope: &ToolScope,
        workspace: &Path,
        name: &str,
        arguments: &Value,
    ) -> ToolOutcome {
        if !cfg!(target_os = "linux") {
            return ToolOutcome::error("No desktop on this host.");
        }
        if let Err(error) = self.ensure_ready() {
            return ToolOutcome::error(error);
        }
        if !self
            .arbiter
            .wait_for_turn(marble, &scope.task_id, OWNER_IDLE)
        {
            return ToolOutcome::error("The desktop is busy; your turn remains queued.");
        }
        let session_id = if name == DESKTOP_STATUS {
            None
        } else {
            match self.current_session_id() {
                Ok(session_id) => Some(session_id),
                Err(error) => return ToolOutcome::error(error),
            }
        };
        let mut forwarded = arguments.clone();
        let mut then_screenshot = false;
        if let Some(object) = forwarded.as_object_mut() {
            then_screenshot = object
                .remove("thenScreenshot")
                .and_then(|value| value.as_bool())
                == Some(true);
            object.remove("attach");
            if let Some(session_id) = &session_id {
                object.insert("sessionId".into(), json!(session_id));
            }
        } else if session_id.is_some() {
            return ToolOutcome::error("Desktop tool arguments must be an object");
        }
        let outcome = match name {
            DESKTOP_STATUS => self.call("status", json!({})),
            DESKTOP_SCREENSHOT => self.call("frame", json!({"sessionId":forwarded["sessionId"]})),
            DESKTOP_OBSERVE => self.call(
                "observe",
                json!({"sessionId":forwarded["sessionId"],"query":forwarded["query"]}),
            ),
            DESKTOP_ACT => self.call("act", forwarded.clone()),
            DESKTOP_INPUT => self.execute_input(&forwarded, workspace, then_screenshot),
            DESKTOP_LAUNCH_APP => {
                let mut forwarded = forwarded.clone();
                if let Err(error) = self.resolve_launch_entry(&mut forwarded) {
                    return ToolOutcome::error(error);
                }
                let action = forwarded["action"].as_str().unwrap_or("launch").to_owned();
                let mut launch = json!({
                    "action":action,
                    "sessionId":forwarded["sessionId"],
                });
                if let Some(entry_id) = forwarded.get("desktopEntryId") {
                    launch["desktopEntryId"] = entry_id.clone();
                }
                if let Some(command) = forwarded.get("command") {
                    launch["command"] = command.clone();
                }
                self.call("launch_app", launch).map(|mut result| {
                    if action == "launch" {
                        match self.capture_frame_after_input(
                            forwarded["sessionId"].as_str().unwrap_or_default(),
                        ) {
                            Ok(frame) => {
                                if let (Some(result), Some(frame)) =
                                    (result.as_object_mut(), frame.as_object())
                                {
                                    for (key, value) in frame {
                                        result.insert(key.clone(), value.clone());
                                    }
                                }
                            }
                            Err(error) => {
                                result["screenshotError"] = json!(error);
                            }
                        }
                    }
                    result
                })
            }
            DESKTOP_WINDOWS => self.call(
                "windows",
                json!({"action":"list","sessionId":forwarded["sessionId"]}),
            ),
            DESKTOP_WAIT => self.wait_for_frame(&forwarded),
            _ => return ToolOutcome::error(format!("unknown desktop tool {name}")),
        };
        match outcome {
            Ok(mut result) => {
                if matches!(name, DESKTOP_OBSERVE | DESKTOP_ACT) {
                    self.remember_observation_targets(&result);
                }
                if name == DESKTOP_LAUNCH_APP {
                    let mut ids = Vec::new();
                    for value in [
                        arguments.get("desktopEntryId"),
                        arguments.get("command"),
                        result.get("desktopEntryId"),
                        result.get("app"),
                        result.get("focusedApp"),
                        result.get("program"),
                    ]
                    .into_iter()
                    .flatten()
                    {
                        if let Some(id) = value.as_str() {
                            ids.push(id.to_owned());
                        }
                    }
                    match result.get("wmClass") {
                        Some(Value::String(class)) => ids.push(class.clone()),
                        Some(Value::Array(classes)) => {
                            ids.extend(classes.iter().filter_map(Value::as_str).map(str::to_owned));
                        }
                        _ => {}
                    }
                    self.remember_launched_app(&scope.task_id, ids);
                }
                let mut screenshot = None;
                if result["jpeg"].is_string() {
                    // A frame payload — a screenshot or the frame a wait returns
                    // — is saved and attached as an image, never inline text:
                    // one base64 frame in the transcript is larger than the rest
                    // of the conversation combined.
                    let encoded = result["jpeg"].as_str().unwrap_or_default();
                    let Ok(bytes) =
                        base64::Engine::decode(&base64::engine::general_purpose::STANDARD, encoded)
                    else {
                        return ToolOutcome::error(
                            "Desktop screenshot returned an invalid JPEG frame",
                        );
                    };
                    let path = match save_screenshot(workspace, &bytes) {
                        Ok(path) => path,
                        Err(error) => {
                            return ToolOutcome::error(format!(
                                "Desktop screenshot could not be saved: {error}"
                            ));
                        }
                    };
                    let canonical_workspace = workspace
                        .canonicalize()
                        .unwrap_or_else(|_| workspace.to_path_buf());
                    let canonical_path = path.canonicalize().unwrap_or_else(|_| path.clone());
                    let attach_path = canonical_path
                        .strip_prefix(&canonical_workspace)
                        .unwrap_or(&canonical_path)
                        .to_string_lossy()
                        .to_string();
                    // `path` is the absolute capture location — the first field
                    // a model reaches for — while `attachPath` stays the
                    // workspace-relative form glass.reply.attach also accepts.
                    result["path"] = json!(canonical_path.to_string_lossy().to_string());
                    result["attachPath"] = json!(attach_path);
                    result["absolutePath"] = json!(canonical_path.to_string_lossy().to_string());
                    result["captureId"] = json!(
                        path.file_stem()
                            .map(|name| name.to_string_lossy().into_owned())
                            .unwrap_or_default()
                    );
                    result["workspaceRoot"] =
                        json!(canonical_workspace.to_string_lossy().to_string());
                    result.as_object_mut().unwrap().remove("jpeg");
                    screenshot = Some(bytes);
                }
                let text = result.to_string();
                if name == DESKTOP_OBSERVE {
                    let lower = text.to_ascii_lowercase();
                    if lower.contains("sign in") || lower.contains("login") {
                        self.arbiter
                            .set_needs_user(marble, &scope.task_id, "sign_in");
                    }
                }
                let outcome = ToolOutcome::ok(text);
                if let Some(bytes) = screenshot {
                    outcome.with_image("image/jpeg", &bytes)
                } else {
                    outcome
                }
            }
            Err(error) => ToolOutcome::error(error),
        }
    }

    fn launch_applications(&self, session_id: &str) -> Result<Vec<(String, String)>, String> {
        let listed = self.call(
            "launch_app",
            json!({"action":"list","sessionId":session_id}),
        )?;
        Ok(listed["applications"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|entry| {
                Some((
                    entry["desktopEntryId"].as_str()?.to_owned(),
                    entry["name"].as_str().unwrap_or_default().to_owned(),
                ))
            })
            .collect())
    }

    fn resolve_launch_entry(&self, forwarded: &mut Value) -> Result<(), String> {
        if forwarded["action"].as_str().unwrap_or("launch") != "launch"
            || forwarded.get("desktopEntryId").is_some()
            || forwarded
                .get("command")
                .and_then(Value::as_str)
                .is_some_and(|command| !command.trim().is_empty())
        {
            return Ok(());
        }
        let query = forwarded["app"]
            .as_str()
            .map(str::trim)
            .filter(|query| !query.is_empty())
            .ok_or("launch needs one of app, desktopEntryId, or command")?;
        let session_id = forwarded["sessionId"]
            .as_str()
            .ok_or("desktop session is unavailable")?;
        let entries = self.launch_applications(session_id)?;
        let Some(entry_id) = choose_launch_entry(&entries, query) else {
            let available = entries
                .iter()
                .take(8)
                .map(|(id, name)| format!("{name} ({id})"))
                .collect::<Vec<_>>()
                .join(", ");
            return Err(format!(
                "no installed application matches {query:?}. Available applications include: {available}"
            ));
        };
        forwarded["desktopEntryId"] = json!(entry_id);
        Ok(())
    }

    fn capture_frame_after_input(&self, session_id: &str) -> Result<Value, String> {
        if session_id.is_empty() {
            return Err("desktop session is unavailable".into());
        }
        let status = self.call("status", json!({}))?;
        let watermark = status["frameSeq"].as_u64().unwrap_or_default();
        match self.call(
            "frame",
            json!({"sessionId":session_id,"after":watermark,"timeoutMs":300}),
        ) {
            Ok(mut frame) => {
                frame["frameAfterInput"] = json!(true);
                frame["frameWatermark"] = json!(watermark);
                Ok(frame)
            }
            Err(wait_error) => {
                let mut frame = self.call("frame", json!({"sessionId":session_id}))?;
                frame["frameAfterInput"] = json!(false);
                frame["frameWatermark"] = json!(watermark);
                frame["frameWaitError"] = json!(wait_error);
                Ok(frame)
            }
        }
    }

    fn execute_input(
        &self,
        forwarded: &Value,
        workspace: &Path,
        then_screenshot: bool,
    ) -> Result<Value, String> {
        let has_steps = forwarded["steps"].is_array();
        let has_actions = forwarded["actions"].is_array();
        if has_steps && has_actions {
            return Err("use either steps or actions, not both".into());
        }
        let steps = if has_steps {
            forwarded["steps"].as_array()
        } else {
            forwarded["actions"].as_array()
        };
        let mut result = if let Some(steps) = steps {
            if forwarded.get("action").is_some() {
                return Err("use either action or steps, not both".into());
            }
            if steps.is_empty() || steps.len() > 32 {
                return Err("steps must contain 1 to 32 input actions".into());
            }
            let mut step_results = Vec::new();
            let mut last = Value::Null;
            let mut stopped_at = None;
            let mut owner_interrupted = false;
            for (index, step) in steps.iter().enumerate() {
                if self.arbiter.user_holds_control() {
                    owner_interrupted = true;
                    stopped_at = Some(index);
                    break;
                }
                if !step.is_object() {
                    return Err(format!("steps[{index}] must be an object"));
                }
                let mut normalized = step.clone();
                {
                    let Some(object) = normalized.as_object_mut() else {
                        return Err(format!("steps[{index}] must be an object"));
                    };
                    object.insert("sessionId".into(), forwarded["sessionId"].clone());
                    if object.get("app").is_none() && forwarded.get("app").is_some() {
                        object.insert("app".into(), forwarded["app"].clone());
                    }
                    object.remove("thenScreenshot");
                    object.remove("attach");
                    object.remove("steps");
                    object.remove("actions");
                }
                normalize_input_action(&mut normalized)
                    .map_err(|error| format!("steps[{index}]: {error}"))?;
                let outcome = self.execute_single_input(&normalized, workspace)?;
                let sent = outcome["sent"].as_bool().unwrap_or(true);
                step_results.push(json!({
                    "index": index,
                    "action": normalized["action"].clone(),
                    "result": outcome,
                }));
                last = step_results
                    .last()
                    .map(|step| step["result"].clone())
                    .unwrap_or_default();
                if !sent {
                    stopped_at = Some(index);
                    break;
                }
            }
            let completed = step_results.len();
            let mut batch = json!({
                "sent": stopped_at.is_none() && completed == steps.len(),
                "steps": step_results,
                "stepCount": completed,
                "requestedStepCount": steps.len(),
            });
            if let Some(index) = stopped_at {
                batch["stoppedAtStep"] = json!(index);
                if owner_interrupted {
                    batch["reason"] = json!("owner took control of the desktop");
                } else if let Some(reason) = last.get("reason") {
                    batch["reason"] = reason.clone();
                }
            }
            if let Some(object) = batch.as_object_mut() {
                for key in [
                    "lease",
                    "focusedApp",
                    "focusedWindowId",
                    "targetWindowId",
                    "focusWarning",
                ] {
                    if let Some(value) = last.get(key) {
                        object.insert(key.into(), value.clone());
                    }
                }
            }
            batch
        } else {
            let mut normalized = forwarded.clone();
            if let Some(object) = normalized.as_object_mut() {
                object.remove("steps");
                object.remove("actions");
            }
            normalize_input_action(&mut normalized)?;
            self.execute_single_input(&normalized, workspace)?
        };
        if then_screenshot {
            match self
                .capture_frame_after_input(forwarded["sessionId"].as_str().unwrap_or_default())
            {
                Ok(frame) => {
                    if let (Some(result), Some(frame)) = (result.as_object_mut(), frame.as_object())
                    {
                        for (key, value) in frame {
                            result.insert(key.clone(), value.clone());
                        }
                    }
                }
                Err(error) => {
                    result["screenshotError"] = json!(error);
                }
            }
        }
        Ok(result)
    }

    fn execute_single_input(&self, forwarded: &Value, workspace: &Path) -> Result<Value, String> {
        if forwarded["action"].as_str() == Some("paste") {
            let Some(text) = forwarded["text"].as_str().filter(|text| !text.is_empty()) else {
                return Err("paste needs non-empty text".into());
            };
            self.paste_text(
                forwarded["sessionId"].as_str().unwrap_or_default(),
                text,
                forwarded["app"].as_str(),
                Some(workspace),
                true,
                false,
            )
        } else {
            self.call("input", forwarded.clone())
        }
    }

    fn paste_text(
        &self,
        session_id: &str,
        text: &str,
        app: Option<&str>,
        workspace: Option<&Path>,
        verify_focus: bool,
        owner: bool,
    ) -> Result<Value, String> {
        let app_identity = app
            .map(str::to_owned)
            .or_else(|| {
                if owner {
                    self.focused_app_timed(Duration::from_millis(500))
                } else {
                    self.focused_app()
                }
            })
            .unwrap_or_default();
        let terminal = {
            let compact = app_identity
                .chars()
                .filter(|character| character.is_ascii_alphanumeric())
                .flat_map(char::to_lowercase)
                .collect::<String>();
            let exact_terminal = matches!(
                compact.as_str(),
                "foot" | "contour" | "st" | "rio" | "kgx" | "ptyxis" | "cosmicterm"
            );
            exact_terminal
                || [
                    "terminal",
                    "ghostty",
                    "xterm",
                    "alacritty",
                    "wezterm",
                    "kitty",
                    "konsole",
                    "tilix",
                ]
                .iter()
                .any(|needle| compact.contains(needle))
        };
        let keys = if terminal {
            vec!["Control", "Shift", "v"]
        } else {
            vec!["Control", "v"]
        };
        let mut chord = json!({
            "action":"key-chord",
            "sessionId":session_id,
            "keys":keys,
        });
        if let Some(app) = app {
            chord["app"] = json!(app);
        }
        if !verify_focus {
            chord["verifyFocus"] = json!(false);
        }
        let write_clipboard = if owner {
            self.call_in_workspace_timed(
                "owner-clipboard",
                json!({"sessionId":session_id,"text":text}),
                None,
                Some(OWNER_INPUT_TIMEOUT),
            )
        } else {
            let workspace_storage;
            let workspace = match workspace {
                Some(workspace) => workspace,
                None => {
                    let status = self.call("status", json!({}))?;
                    let root = status["workspaceRoot"]
                        .as_str()
                        .filter(|root| !root.is_empty())
                        .ok_or_else(|| "desktop status did not include workspaceRoot".to_owned())?;
                    workspace_storage = PathBuf::from(root);
                    workspace_storage.as_path()
                }
            };
            self.call_in_workspace(
                "clipboard",
                json!({"action":"write","sessionId":session_id,"text":text}),
                Some(workspace),
            )
        };
        write_clipboard.and_then(|_| {
            if owner {
                self.call_in_workspace_timed("owner-input", chord, None, Some(OWNER_INPUT_TIMEOUT))
            } else {
                self.call("input", chord)
            }
        })
    }

    fn call(&self, action: &str, value: Value) -> Result<Value, String> {
        self.call_in_workspace(action, value, None)
    }

    fn call_in_workspace(
        &self,
        action: &str,
        value: Value,
        workspace: Option<&Path>,
    ) -> Result<Value, String> {
        self.call_in_workspace_timed(action, value, workspace, None)
    }

    fn call_in_workspace_timed(
        &self,
        action: &str,
        value: Value,
        workspace: Option<&Path>,
        timeout_override: Option<Duration>,
    ) -> Result<Value, String> {
        #[cfg(target_os = "linux")]
        {
            use std::io::{BufReader, Read, Write};
            use std::os::unix::net::UnixStream;
            let mut stream = UnixStream::connect(&self.socket)
                .map_err(|error| format!("Desktop agent unavailable: {error}"))?;
            let timeout = timeout_override.unwrap_or_else(|| {
                if matches!(action, "start" | "start_selected") {
                    Duration::from_secs(75)
                } else if action == "launch_app" && value["action"].as_str() != Some("list") {
                    // The desktop service can spend a minute verifying a cold
                    // Chromium window. One EAGAIN retry below extends the full
                    // readiness wait without reissuing the launch or risking a
                    // duplicate browser process.
                    Duration::from_secs(45)
                } else {
                    Duration::from_secs(15)
                }
            });
            stream
                .set_read_timeout(Some(timeout))
                .map_err(|error| error.to_string())?;
            stream
                .set_write_timeout(Some(timeout))
                .map_err(|error| error.to_string())?;
            let mut request = if action == "frame" {
                let mut request = json!({"action":action,"sessionId":value["sessionId"]});
                for key in ["after", "content", "timeoutMs", "labels", "region"] {
                    if !value[key].is_null() {
                        request[key] = value[key].clone();
                    }
                }
                request
            } else if action == "start_selected" {
                let mut request = json!({"action":action});
                if let Some(fields) = value.as_object()
                    && let Some(request_object) = request.as_object_mut()
                {
                    for (key, value) in fields {
                        request_object.insert(key.clone(), value.clone());
                    }
                }
                request
            } else {
                json!({"action":action,"value":value})
            };
            if let Some(workspace) = workspace {
                request["workspace"] = json!(workspace.to_string_lossy().to_string());
            }
            serde_json::to_writer(&mut stream, &request).map_err(|error| error.to_string())?;
            stream.write_all(b"\n").map_err(|error| error.to_string())?;
            let launch_response_retries =
                usize::from(action == "launch_app" && value["action"].as_str() != Some("list"));
            let mut response = String::new();
            let mut reader = BufReader::new(stream).take(16 * 1024 * 1024);
            read_agent_response_line(&mut reader, &mut response, launch_response_retries).map_err(
                |error| {
                    if launch_response_retries > 0 && socket_read_timeout_is_retryable(&error) {
                        "The desktop application is still starting after ninety seconds; retry the launch or check glass.desktop.status before assuming it failed".to_owned()
                    } else {
                        format!("Desktop agent response failed while waiting for {action}: {error}")
                    }
                },
            )?;
            let response: Value =
                serde_json::from_str(&response).map_err(|error| error.to_string())?;
            if let Some(error) = response["error"].as_str() {
                return Err(error.into());
            }
            Ok(response)
        }
        #[cfg(not(target_os = "linux"))]
        {
            let _ = (action, value, workspace, timeout_override);
            Err("No desktop on this host.".into())
        }
    }

    pub(crate) fn current_session_id(&self) -> Result<String, String> {
        let status = self.call("status", json!({}))?;
        let session_id = status["sessionId"]
            .as_str()
            .filter(|session_id| !session_id.is_empty())
            .map(str::to_owned)
            .ok_or("desktop session is unavailable")?;
        *self
            .current_session_cache
            .lock()
            .unwrap_or_else(|error| error.into_inner()) = Some(session_id.clone());
        Ok(session_id)
    }

    pub(crate) fn cached_current_session_id(&self) -> Option<String> {
        self.current_session_cache
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .clone()
    }

    /// Read Core's AT-SPI-backed focused-editable state for the realtime
    /// keyboard. This is polled by the WebRTC session worker and is bounded
    /// independently so accessibility trouble cannot stall media or input.
    pub(crate) fn input_focus_for_session(&self, session_id: &str) -> Option<Value> {
        self.request_timed(
            "input-focus",
            json!({"sessionId":session_id}),
            Duration::from_millis(500),
        )
        .ok()
    }

    /// Reuse the realtime desktop session while Core continues to accept it.
    /// A fresh status lookup for every pointer-move would double the Unix-socket
    /// round trips in the lowest-latency input path and can wait behind Core's
    /// control mutex. The expected session id is still enforced by Core on every
    /// input, so a stale cache entry cannot inject into a replacement desktop.
    fn realtime_session_id_timed(&self, timeout: Duration) -> Option<String> {
        if let Some(session_id) = self
            .realtime_input_session
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .clone()
        {
            return Some(session_id);
        }
        let session_id = self.current_session_id_timed(timeout)?;
        *self
            .realtime_input_session
            .lock()
            .unwrap_or_else(|error| error.into_inner()) = Some(session_id.clone());
        Some(session_id)
    }

    pub(crate) fn cached_realtime_input_session(&self) -> Option<String> {
        self.realtime_input_session
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .clone()
    }

    pub(crate) fn note_realtime_input_session(&self, session_id: &str) {
        if session_id.is_empty() {
            return;
        }
        *self
            .realtime_input_session
            .lock()
            .unwrap_or_else(|error| error.into_inner()) = Some(session_id.to_owned());
    }

    fn invalidate_realtime_input_session(&self, session_id: &str) {
        let mut stored = self
            .realtime_input_session
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        if stored.as_deref() == Some(session_id) {
            stored.take();
        }
    }

    pub(crate) fn current_session_id_timed(&self, timeout: Duration) -> Option<String> {
        // Core answers with a busy status while another atomic input or
        // lifecycle operation holds its control lock. Poll within the caller's
        // bounded budget so a short in-flight action does not look like a
        // missing desktop to realtime owner input or video recovery.
        let deadline = Instant::now() + timeout;
        loop {
            let remaining = deadline.saturating_duration_since(Instant::now());
            if remaining.is_zero() {
                return None;
            }
            if let Ok(status) = self.request_timed("status", json!({}), remaining)
                && let Some(session_id) = status["sessionId"]
                    .as_str()
                    .filter(|session_id| !session_id.is_empty())
            {
                return Some(session_id.to_owned());
            }
            std::thread::sleep(Duration::from_millis(25).min(remaining));
        }
    }

    /// Best-effort safety stop for realtime input state whose release event
    /// could have been lost when the owner transport disconnected. The id is
    /// the desktop session that actually received realtime input, not merely
    /// the desktop current at cleanup time; a replacement session must not
    /// have its in-flight keys or buttons released by the old transport.
    pub(crate) fn release_transient_input(&self) {
        let session_id = self
            .realtime_input_session
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .clone();
        let Some(session_id) = session_id else {
            return;
        };
        let mut last_error = None;
        for attempt in 0..2 {
            match self.request_timed(
                "release-input",
                json!({"sessionId":session_id}),
                Duration::from_millis(800),
            ) {
                Ok(_) => {
                    let mut stored = self
                        .realtime_input_session
                        .lock()
                        .unwrap_or_else(|error| error.into_inner());
                    if stored.as_deref() == Some(session_id.as_str()) {
                        stored.take();
                    }
                    return;
                }
                Err(error) => {
                    last_error = Some(error);
                    if attempt == 0 {
                        std::thread::sleep(Duration::from_millis(150));
                    }
                }
            }
        }
        if let Some(error) = last_error {
            tracing::debug!(error = %error, "Realtime desktop input release failed");
        }
    }

    pub(crate) fn managed_virtual_agent_desktop(&self) -> bool {
        let status = self.api_status();
        self.manager.is_some()
            && status["lease"].as_str().unwrap_or("agent") == "agent"
            && status["mode"]
                .as_str()
                .is_none_or(|mode| mode == "managedVirtualSession")
    }

    pub fn api_status(&self) -> Value {
        match self.call_in_workspace_timed(
            "status",
            json!({}),
            None,
            Some(Duration::from_millis(500)),
        ) {
            Ok(status) => {
                *self
                    .status_cache
                    .lock()
                    .unwrap_or_else(|error| error.into_inner()) = Some(status.clone());
                status
            }
            Err(error) => {
                let cached = self
                    .status_cache
                    .lock()
                    .unwrap_or_else(|error| error.into_inner())
                    .clone();
                match cached {
                    Some(mut status) => {
                        if let Some(object) = status.as_object_mut() {
                            object.insert("statusStale".into(), json!(true));
                            object.insert("statusError".into(), json!(error));
                        }
                        status
                    }
                    None => json!({
                        "available": false,
                        "captureAvailable": false,
                        "sessionAvailable": false,
                        "starting": self.manager.is_some(),
                        "sessionId": null,
                        "reason": error,
                    }),
                }
            }
        }
    }

    pub fn capture_screen(&self) -> Result<(Vec<u8>, &'static str), String> {
        self.ensure_ready()?;
        let session_id = self.current_session_id()?;
        let frame = self.call("frame", json!({"sessionId":session_id}))?;
        let encoded = frame["jpeg"]
            .as_str()
            .ok_or("Desktop capture returned no frame")?;
        let bytes = base64::Engine::decode(&base64::engine::general_purpose::STANDARD, encoded)
            .map_err(|_| "Desktop capture returned an invalid JPEG frame".to_owned())?;
        Ok((bytes, "image/jpeg"))
    }

    pub fn request(&self, action: &str, value: Value) -> Result<Value, String> {
        self.call(action, value)
    }

    pub(crate) fn request_timed(
        &self,
        action: &str,
        value: Value,
        timeout: Duration,
    ) -> Result<Value, String> {
        self.call_in_workspace_timed(action, value, None, Some(timeout))
    }

    pub fn release_task(&self, task: &str) {
        self.arbiter.release_task(task);
        self.launched_apps
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .remove(task);
    }

    pub fn claim_stream(&self) -> bool {
        let mut state = self
            .stream_hub
            .state
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        if state.viewers >= MAX_DESKTOP_STREAM_VIEWERS {
            return false;
        }
        state.viewers += 1;
        if !state.capture_running {
            state.capture_running = true;
            state.latest_frame = None;
            state.capture_error = None;
            let hub = Arc::clone(&self.stream_hub);
            let socket = self.socket.clone();
            std::thread::spawn(move || capture_desktop_stream(hub, socket));
        }
        true
    }

    pub fn release_stream(&self) {
        let mut state = self
            .stream_hub
            .state
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        state.viewers = state.viewers.saturating_sub(1);
        if state.viewers == 0 {
            state.latest_frame = None;
            state.capture_error = None;
        }
        self.stream_hub.changed.notify_all();
    }

    pub fn next_stream_frame(
        &self,
        after_sequence: &mut u64,
    ) -> Result<Option<Arc<Vec<u8>>>, String> {
        let mut state = self
            .stream_hub
            .state
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        loop {
            if state.sequence > *after_sequence
                && let Some(frame) = state.latest_frame.as_ref()
            {
                *after_sequence = state.sequence;
                return Ok(Some(Arc::clone(frame)));
            }
            if let Some(error) = state.capture_error.as_ref() {
                return Err(error.clone());
            }
            if state.viewers == 0 {
                return Ok(None);
            }
            let (next, timeout) = self
                .stream_hub
                .changed
                .wait_timeout(state, Duration::from_secs(15))
                .unwrap_or_else(|error| error.into_inner());
            state = next;
            if timeout.timed_out() && state.sequence <= *after_sequence {
                return Err("desktop stream frame timed out".into());
            }
        }
    }

    pub fn latest_frame_jpeg(&self) -> Result<Vec<u8>, String> {
        let status = self.call("status", json!({}))?;
        let session_id = status["sessionId"]
            .as_str()
            .ok_or("desktop session is unavailable")?;
        let frame = self.call("frame", json!({"sessionId":session_id}))?;
        frame["jpeg"]
            .as_str()
            .and_then(|encoded| {
                base64::Engine::decode(&base64::engine::general_purpose::STANDARD, encoded).ok()
            })
            .ok_or_else(|| "desktop frame is unavailable".into())
    }

    fn frame_jpeg_after(
        &self,
        session_id: &str,
        after: u64,
        content: Option<u64>,
        timeout: Duration,
    ) -> Result<Option<(u64, u64, Vec<u8>)>, String> {
        let mut request = json!({
            "sessionId":session_id,
            "after":after,
            "timeoutMs":timeout.as_millis().min(u128::from(u64::MAX)) as u64,
        });
        if let Some(content) = content {
            request["content"] = json!(content);
        }
        let frame = self.call("frame", request)?;
        if frame["timeout"].as_bool() == Some(true) {
            return Ok(None);
        }
        if let Some(error) = frame["error"].as_str() {
            return Err(error.to_owned());
        }
        let seq = frame["seq"]
            .as_u64()
            .ok_or("desktop frame is unavailable")?;
        let content = frame["content"]
            .as_u64()
            .ok_or("desktop frame is unavailable")?;
        let jpeg = frame["jpeg"]
            .as_str()
            .and_then(|encoded| {
                base64::Engine::decode(&base64::engine::general_purpose::STANDARD, encoded).ok()
            })
            .ok_or_else(|| "desktop frame is unavailable".to_owned())?;
        Ok(Some((seq, content, jpeg)))
    }

    fn wait_for_frame(&self, arguments: &Value) -> Result<Value, String> {
        let session = arguments["sessionId"]
            .as_str()
            .ok_or("sessionId is required")?;
        let before = self.call("status", json!({}))?;
        if before["sessionId"].as_str() == Some(session)
            && let Some(failure) = before["lastLaunchError"].as_str()
        {
            return Err(format!(
                "The application launch already failed, so there is nothing to wait for: {failure}"
            ));
        }
        let sequence = before["frameSeq"].as_u64().unwrap_or_default();
        let timeout = arguments["timeoutMs"].as_u64().unwrap_or(5000).min(30_000);
        let deadline = Instant::now() + Duration::from_millis(timeout);
        while Instant::now() < deadline {
            let frame = self.call("frame", json!({"sessionId":session}))?;
            if frame["seq"].as_u64().is_some_and(|seq| seq != sequence) {
                return Ok(frame);
            }
            std::thread::sleep(Duration::from_millis(100));
        }
        Err("desktop did not change before the wait timed out".into())
    }
}

fn capture_desktop_stream(hub: Arc<DesktopStreamHub>, socket: PathBuf) {
    let mut desktop = DesktopProxy::new(socket);
    desktop.stream_hub = Arc::clone(&hub);
    let mut session_id = None::<String>;
    let mut after = 0u64;
    let mut content = None::<u64>;
    let mut unchanged_timeouts = 0u8;
    loop {
        {
            let mut state = hub.state.lock().unwrap_or_else(|error| error.into_inner());
            if state.viewers == 0 {
                state.capture_running = false;
                state.latest_frame = None;
                hub.changed.notify_all();
                return;
            }
        }

        if session_id.is_none() {
            session_id = desktop.current_session_id_timed(Duration::from_millis(500));
            after = 0;
            content = None;
            unchanged_timeouts = 0;
        }
        let Some(session) = session_id.clone() else {
            let mut state = hub.state.lock().unwrap_or_else(|error| error.into_inner());
            if state.viewers == 0 {
                state.capture_running = false;
                state.latest_frame = None;
                hub.changed.notify_all();
                return;
            }
            state.capture_error = Some("desktop session is unavailable".into());
            hub.changed.notify_all();
            drop(state);
            std::thread::sleep(Duration::from_millis(250));
            continue;
        };

        let skip_content = if unchanged_timeouts >= DESKTOP_STREAM_HEARTBEAT_TIMEOUTS {
            None
        } else {
            content
        };
        let frame =
            desktop.frame_jpeg_after(&session, after, skip_content, DESKTOP_STREAM_FRAME_TIMEOUT);
        let mut state = hub.state.lock().unwrap_or_else(|error| error.into_inner());
        if state.viewers == 0 {
            state.capture_running = false;
            state.latest_frame = None;
            hub.changed.notify_all();
            return;
        }
        match frame {
            Ok(Some((seq, next_content, jpeg))) => {
                after = seq;
                content = Some(next_content);
                unchanged_timeouts = 0;
                state.sequence = state.sequence.wrapping_add(1);
                state.latest_frame = Some(Arc::new(jpeg));
                state.capture_error = None;
                hub.changed.notify_all();
            }
            Ok(None) => {
                unchanged_timeouts = unchanged_timeouts.saturating_add(1);
                drop(state);
                continue;
            }
            Err(error) => {
                session_id = None;
                after = 0;
                content = None;
                unchanged_timeouts = 0;
                state.capture_error = Some(error);
                hub.changed.notify_all();
                drop(state);
                std::thread::sleep(Duration::from_millis(250));
            }
        }
    }
}

fn focused_app_from_status(value: &Value) -> Option<String> {
    for key in [
        "focusedApp",
        "frontApp",
        "activeApp",
        "activeApplication",
        "app",
    ] {
        if let Some(app) = value.get(key).and_then(Value::as_str) {
            let app = app.trim();
            if !app.is_empty() {
                return Some(app.to_owned());
            }
        }
    }
    value["windows"]
        .as_array()?
        .iter()
        .find(|window| {
            window["focused"] == true || window["isFocused"] == true || window["active"] == true
        })
        .and_then(|window| {
            ["app", "application", "processName", "owner"]
                .iter()
                .find_map(|key| window.get(*key).and_then(Value::as_str))
                .map(str::to_owned)
        })
}

fn save_screenshot(workspace: &Path, bytes: &[u8]) -> Result<PathBuf, String> {
    let workspace = workspace
        .canonicalize()
        .map_err(|error| format!("desktop workspace is unavailable: {error}"))?;
    let artifacts = workspace.join(".gc-artifacts");
    std::fs::create_dir_all(&artifacts).map_err(|error| error.to_string())?;
    let artifacts = artifacts
        .canonicalize()
        .map_err(|error| error.to_string())?;
    if !artifacts.starts_with(&workspace) {
        return Err("desktop artifacts must stay inside the chat workspace".into());
    }
    let directory = artifacts.join("desktop");
    std::fs::create_dir_all(&directory).map_err(|error| error.to_string())?;
    let directory = directory
        .canonicalize()
        .map_err(|error| error.to_string())?;
    if !directory.starts_with(&artifacts) {
        return Err("desktop artifacts must stay inside .gc-artifacts".into());
    }
    let path = directory.join(format!("desktop-{}.jpg", crate::next_request_id()));
    std::fs::write(&path, bytes).map_err(|error| error.to_string())?;
    Ok(path)
}

pub fn default_socket() -> PathBuf {
    if let Some(data) = std::env::var_os("XDG_DATA_HOME").filter(|value| !value.is_empty()) {
        return PathBuf::from(data)
            .join("glass-core")
            .join("desktop-agent.sock");
    }
    std::env::var_os("HOME")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("."))
        .join(".local/share/glass-core/desktop-agent.sock")
}

#[cfg(target_os = "linux")]
fn resolve_executable(path: &Path) -> Option<PathBuf> {
    if path.is_absolute() || path.components().count() > 1 {
        return path.canonicalize().ok().filter(|path| path.is_file());
    }
    let name = path.as_os_str();
    std::env::var_os("PATH").and_then(|paths| {
        std::env::split_paths(&paths).find_map(|directory| {
            let candidate = directory.join(name);
            candidate
                .canonicalize()
                .ok()
                .filter(|candidate| candidate.is_file())
        })
    })
}

#[cfg(target_os = "linux")]
fn same_file(left: &Path, right: &Path) -> bool {
    use std::os::unix::fs::MetadataExt;
    match (std::fs::metadata(left), std::fs::metadata(right)) {
        (Ok(left), Ok(right)) => left.dev() == right.dev() && left.ino() == right.ino(),
        _ => false,
    }
}

#[cfg(target_os = "linux")]
fn process_matches_binary(pid: u32, binary: &Path) -> bool {
    let Ok(exe) = std::fs::read_link(format!("/proc/{pid}/exe")) else {
        return false;
    };
    if exe.to_string_lossy().ends_with(" (deleted)") {
        return false;
    }
    resolve_executable(binary).is_some_and(|expected| same_file(&exe, &expected))
}

#[cfg(target_os = "linux")]
fn process_is_private_desktop_agent(pid: u32) -> bool {
    std::fs::read(format!("/proc/{pid}/cmdline"))
        .map(|bytes| {
            bytes
                .split(|byte| *byte == 0)
                .any(|part| part == b"_desktop-agent")
        })
        .unwrap_or(false)
}

#[cfg(target_os = "linux")]
fn process_start_time(pid: u32) -> Option<u64> {
    let stat = std::fs::read_to_string(format!("/proc/{pid}/stat")).ok()?;
    let after_comm = stat.rsplit_once(')')?.1;
    after_comm.split_whitespace().nth(19)?.parse().ok()
}

#[cfg(target_os = "linux")]
fn desktop_socket_peer(socket: &Path) -> Option<(u32, u64)> {
    use std::os::fd::AsRawFd;
    use std::os::unix::net::UnixStream;
    let stream = UnixStream::connect(socket).ok()?;
    let mut credentials: libc::ucred = unsafe { std::mem::zeroed() };
    let mut length = std::mem::size_of::<libc::ucred>() as libc::socklen_t;
    let result = unsafe {
        libc::getsockopt(
            stream.as_raw_fd(),
            libc::SOL_SOCKET,
            libc::SO_PEERCRED,
            &mut credentials as *mut libc::ucred as *mut libc::c_void,
            &mut length,
        )
    };
    if result != 0 || credentials.pid <= 0 {
        return None;
    }
    let pid = credentials.pid as u32;
    process_start_time(pid).map(|started| (pid, started))
}

#[cfg(target_os = "linux")]
fn process_alive(pid: u32) -> bool {
    if let Ok(stat) = std::fs::read_to_string(format!("/proc/{pid}/stat"))
        && stat
            .rsplit(')')
            .next()
            .is_some_and(|rest| rest.split_whitespace().next() == Some("Z"))
    {
        return false;
    }
    let result = unsafe { libc::kill(pid as libc::pid_t, 0) };
    result == 0 || std::io::Error::last_os_error().raw_os_error() == Some(libc::EPERM)
}

#[cfg(target_os = "linux")]
fn process_matches(pid: u32, started: u64) -> bool {
    process_start_time(pid) == Some(started) && process_alive(pid)
}

#[cfg(target_os = "linux")]
fn terminate_process(pid: u32, started: u64) {
    if !process_matches(pid, started) {
        return;
    }
    unsafe {
        libc::kill(pid as libc::pid_t, libc::SIGTERM);
    }
    let deadline = Instant::now() + Duration::from_secs(4);
    while Instant::now() < deadline && process_matches(pid, started) {
        std::thread::sleep(Duration::from_millis(50));
    }
    if process_matches(pid, started) {
        unsafe {
            libc::kill(pid as libc::pid_t, libc::SIGKILL);
        }
    }
    let deadline = Instant::now() + Duration::from_secs(2);
    while Instant::now() < deadline && process_matches(pid, started) {
        std::thread::sleep(Duration::from_millis(50));
    }
}

#[cfg(target_os = "linux")]
fn desktop_agent_log_tail(path: &Path) -> String {
    let Ok(contents) = std::fs::read_to_string(path) else {
        return String::new();
    };
    let tail = contents
        .lines()
        .rev()
        .take(6)
        .collect::<Vec<_>>()
        .into_iter()
        .rev()
        .collect::<Vec<_>>()
        .join("; ");
    if tail.trim().is_empty() {
        String::new()
    } else {
        format!(
            "; agent log: {}",
            tail.chars().take(500).collect::<String>()
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn owner_input_matches_the_direct_desktop_shape() {
        for value in [
            json!({"action":"pointer-move","x":0.1,"y":0.9}),
            json!({"action":"pointer-click","x":0.5,"y":0.5,"button":"left"}),
            json!({"action":"pointer-click","x":0.5,"y":0.5,"button":"right"}),
            json!({"action":"pointer-double-click","x":0.5,"y":0.5}),
            json!({"action":"pointer-triple-click","x":0.5,"y":0.5,"button":"left"}),
            json!({"action":"pointer-drag","x":0.2,"y":0.2,"toX":0.8,"toY":0.7}),
            json!({"action":"pointer-button","button":"right","pressed":true}),
            json!({"action":"scroll","x":0.5,"y":0.5,"deltaX":0,"deltaY":-40}),
            json!({"action":"scroll","x":0.5,"y":0.5,"deltaY":-40}),
            json!({"action":"key","key":"Enter","pressed":true}),
            json!({"action":"key-tap","key":"ArrowLeft"}),
            json!({"action":"key-tap","key":"Esc"}),
            json!({"action":"key-chord","keys":["Control","L"]}),
            json!({"action":"key-chord","keys":["Ctrl","A"]}),
            json!({"action":"key-chord","keys":["Control","Shift","V"]}),
            json!({"action":"text","text":"hello\nworld 🌍 東京"}),
        ] {
            assert!(validate_desktop_input(&value).is_ok(), "{value}");
        }
        for value in [
            json!({"action":"pointer-click","x":2,"y":0.5,"button":"left"}),
            json!({"action":"pointer-double-click","x":0.5,"y":0.5,"button":"middle","pressed":true}),
            json!({"action":"pointer-drag","x":0.2,"y":0.2,"toX":1.2,"toY":0.7}),
            json!({"action":"pointer-button","x":0.5,"button":"middle","pressed":true}),
            json!({"action":"scroll","x":0.5,"y":0.5,"deltaX":0,"deltaY":900}),
            json!({"action":"scroll","x":0.5,"y":0.5,"deltaY":"40"}),
            json!({"action":"scroll","x":0.5,"y":0.5,"deltaX":null}),
            json!({"action":"scroll","x":0.5,"y":0.5}),
            json!({"action":"key-chord","keys":["L","A"]}),
            json!({"action":"key-chord","keys":["Control","Control","L"]}),
            json!({"action":"key-chord","keys":["Ctrl","Control","A"]}),
            json!({"action":"text","text":"x".repeat(513)}),
            json!({"action":"text","text":"secret","path":"outside"}),
            json!({"action":"text","text":"bad\u{7}"}),
            json!({"action":"pointer-click","x":0.5,"y":0.5,"button":"left","pressed":true}),
        ] {
            assert!(validate_desktop_input(&value).is_err(), "{value}");
        }
    }

    #[test]
    fn owner_paste_normalizes_clipboard_newlines_and_rejects_control_bytes() {
        assert_eq!(
            normalize_owner_paste("first\r\nsecond\rthird\n🌍").unwrap(),
            "first\nsecond\nthird\n🌍"
        );
        assert!(normalize_owner_paste("bad\u{7}").is_err());
        assert!(normalize_owner_paste("").is_err());
        assert!(normalize_owner_paste(&"x".repeat(4097)).is_ok());
        assert!(normalize_owner_paste(&"x".repeat(MAX_OWNER_PASTE_BYTES + 1)).is_err());
    }

    #[test]
    fn host_adds_the_current_session_to_owner_input() {
        let input = json!({"action":"key-tap","key":"Enter"});
        assert_eq!(
            desktop_input_for_session(input.clone(), "session-7"),
            json!({"action":"key-tap","key":"Enter","sessionId":"session-7"})
        );
        assert_eq!(
            desktop_input_for_realtime_session(input, "session-7"),
            json!({"action":"key-tap","key":"Enter","sessionId":"session-7","verifyFocus":false})
        );
    }

    #[test]
    fn owner_input_requires_the_protocol_that_implements_it() {
        assert!(desktop_agent_protocol_is_current(
            &json!({"agentProtocol":3,"sessionId":"session-current"})
        ));
        assert!(!desktop_agent_protocol_is_current(
            &json!({"agentProtocol":2,"sessionId":"session-current"})
        ));
        assert!(!desktop_agent_protocol_is_current(
            &json!({"sessionId":"session-current"})
        ));
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn startup_rejects_a_ready_session_from_an_incompatible_agent() {
        use std::io::{BufRead, BufReader, Write};
        use std::os::unix::net::UnixListener;

        let root =
            std::env::temp_dir().join(format!("marble-agent-version-{}", crate::next_request_id()));
        std::fs::create_dir_all(&root).unwrap();
        let socket = root.join("desktop-agent.sock");
        let listener = UnixListener::bind(&socket).unwrap();
        let server = std::thread::spawn(move || {
            for request_index in 0..2 {
                let (stream, _) = listener.accept().unwrap();
                let mut line = String::new();
                BufReader::new(stream.try_clone().unwrap())
                    .read_line(&mut line)
                    .unwrap();
                let response = if request_index == 0 {
                    format!(
                        "{{\"agentProtocol\":3,\"agentPid\":{}}}\n",
                        std::process::id()
                    )
                } else {
                    format!(
                        "{{\"agentProtocol\":2,\"agentPid\":{},\"sessionId\":\"old-session\"}}\n",
                        std::process::id()
                    )
                };
                stream
                    .try_clone()
                    .unwrap()
                    .write_all(response.as_bytes())
                    .unwrap();
            }
        });
        let proxy = DesktopProxy::new(socket).with_manager(
            PathBuf::from("/tmp/glass-agent-version-core"),
            root.join("workspace"),
        );

        let error = proxy
            .ensure_ready()
            .expect_err("protocol 2 must not be adopted");
        assert!(error.contains("incompatible"), "{error}");
        server.join().unwrap();
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn only_pre_injection_owner_input_errors_are_retryable() {
        for error in [
            "The managed desktop session changed; call desktop_status and observe again",
            "No managed desktop session is running",
            "Desktop state unavailable",
            "Desktop agent unavailable: connection refused",
        ] {
            assert!(owner_input_error_is_before_injection(error), "{error}");
        }
        for error in [
            "Resource temporarily unavailable",
            "Could not open the managed display",
            "Desktop input lease is read-only; observation remains available",
        ] {
            assert!(!owner_input_error_is_before_injection(error), "{error}");
        }
    }

    #[test]
    fn arbiter_queues_releases_and_transfers_user_control() {
        let arbiter = DesktopArbiter::default();
        assert!(arbiter.request("lead", "turn-1"));
        assert!(!arbiter.request("engineer", "turn-2"));
        arbiter.release("lead", "turn-1");
        assert_eq!(arbiter.owner(), Some(("engineer".into(), "turn-2".into())));
        arbiter.take_control();
        assert!(arbiter.user_holds_control());
        assert!(!arbiter.request("lead", "turn-3"));
        arbiter.give_back();
        assert!(!arbiter.user_holds_control());
        assert_eq!(arbiter.owner(), Some(("lead".into(), "turn-3".into())));
    }

    #[test]
    fn realtime_control_is_released_only_by_its_owning_session() {
        let arbiter = DesktopArbiter::default();
        arbiter.take_control_for("rtc-old");
        assert!(!arbiter.give_back_for("rtc-new"));
        assert!(arbiter.user_holds_control());
        assert!(arbiter.give_back_for("rtc-old"));
        assert!(!arbiter.user_holds_control());
    }

    #[test]
    fn in_flight_owner_input_finishes_before_the_agent_resumes() {
        let arbiter = DesktopArbiter::default();
        arbiter.take_control_for("rtc-current");
        let completed = arbiter.while_user_holds_control(|| {
            assert!(arbiter.give_back_for("rtc-current"));
            assert!(!arbiter.request("marble", "queued-task"));
            "input-complete"
        });
        assert_eq!(completed, Some("input-complete"));
        assert_eq!(
            arbiter.owner(),
            Some(("marble".to_owned(), "queued-task".to_owned()))
        );
    }

    #[test]
    fn desktop_catalog_contains_only_the_eight_agent_tools() {
        let tools = DesktopProxy::definitions();
        assert_eq!(tools.len(), DESKTOP_TOOLS.len());
        assert!(
            !tools
                .iter()
                .any(|tool| tool.name.contains("file") || tool.name.contains("clipboard"))
        );
    }

    #[test]
    fn task_release_clears_only_its_own_human_handoff() {
        let arbiter = DesktopArbiter::default();
        arbiter.set_needs_user("lead", "task-1", "sign_in");
        arbiter.set_needs_user("engineer", "task-2", "sign_in");
        arbiter.release_task("task-1");
        let snapshot = arbiter.snapshot();
        assert_eq!(snapshot.3, Some(("engineer".into(), "sign_in".into())));
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn frame_jpeg_after_sends_capture_and_content_watermarks() {
        use std::io::{BufRead, BufReader, Write};
        use std::os::unix::net::UnixListener;

        let root = std::env::temp_dir().join(format!("mdf-{}", crate::next_request_id()));
        std::fs::create_dir_all(&root).unwrap();
        let socket = root.join("s");
        let listener = UnixListener::bind(&socket).unwrap();
        let server = std::thread::spawn(move || {
            let (stream, _) = listener.accept().unwrap();
            let mut line = String::new();
            BufReader::new(stream.try_clone().unwrap())
                .read_line(&mut line)
                .unwrap();
            let request: Value = serde_json::from_str(&line).unwrap();
            assert_eq!(request["action"], "frame");
            assert_eq!(request["sessionId"], "session-stream");
            assert_eq!(request["after"], 41);
            assert_eq!(request["content"], 17);
            assert_eq!(request["timeoutMs"], 500);
            stream
                .try_clone()
                .unwrap()
                .write_all(b"{\"seq\":42,\"content\":18,\"jpeg\":\"/9j/2Q==\"}\n")
                .unwrap();
        });

        let frame = DesktopProxy::new(socket)
            .frame_jpeg_after("session-stream", 41, Some(17), Duration::from_millis(500))
            .unwrap()
            .expect("frame response");
        assert_eq!(frame.0, 42);
        assert_eq!(frame.1, 18);
        assert!(!frame.2.is_empty());
        server.join().unwrap();
        let _ = std::fs::remove_dir_all(root);
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn desktop_stream_fans_one_frame_out_to_two_simultaneous_viewers() {
        use std::io::{BufRead, BufReader, Write};
        use std::os::unix::net::UnixListener;
        use std::sync::Barrier;

        // Unix socket paths are short on some Unixes (notably macOS), so this
        // test keeps both the temporary directory and socket filename compact.
        let root = std::env::temp_dir().join(format!("mds-{}", crate::next_request_id()));
        std::fs::create_dir_all(&root).unwrap();
        let socket = root.join("s");
        let listener = UnixListener::bind(&socket).unwrap();
        let server = std::thread::spawn(move || {
            for _ in 0..2 {
                let (stream, _) = listener.accept().unwrap();
                let mut line = String::new();
                BufReader::new(stream.try_clone().unwrap())
                    .read_line(&mut line)
                    .unwrap();
                let request: Value = serde_json::from_str(&line).unwrap();
                let response = match request["action"].as_str() {
                    Some("status") => json!({"sessionId":"session-stream"}),
                    Some("frame") => json!({"seq":1,"content":1,"jpeg":"/9j/2Q=="}),
                    action => panic!("unexpected desktop action {action:?}"),
                };
                stream
                    .try_clone()
                    .unwrap()
                    .write_all(format!("{response}\n").as_bytes())
                    .unwrap();
            }
        });

        let proxy = Arc::new(DesktopProxy::new(socket));
        assert!(proxy.claim_stream());
        assert!(proxy.claim_stream());
        assert!(proxy.claim_stream());
        assert!(proxy.claim_stream());
        assert!(!proxy.claim_stream());
        let barrier = Arc::new(Barrier::new(3));
        let viewers = (0..2)
            .map(|_| {
                let proxy = Arc::clone(&proxy);
                let barrier = Arc::clone(&barrier);
                std::thread::spawn(move || {
                    let mut sequence = 0;
                    barrier.wait();
                    let frame = proxy.next_stream_frame(&mut sequence).unwrap().unwrap();
                    (sequence, frame)
                })
            })
            .collect::<Vec<_>>();
        barrier.wait();
        let first = viewers
            .into_iter()
            .map(|viewer| viewer.join().unwrap())
            .collect::<Vec<_>>();
        assert_eq!(first[0].0, first[1].0);
        assert_eq!(first[0].1.as_ref(), first[1].1.as_ref());
        for _ in 0..4 {
            proxy.release_stream();
        }
        server.join().unwrap();
        let _ = std::fs::remove_dir_all(root);
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn owner_input_reaches_the_desktop_outside_model_metadata() {
        use std::io::{BufRead, BufReader, Write};
        use std::os::unix::net::UnixListener;

        let root =
            std::env::temp_dir().join(format!("marble-owner-input-{}", crate::next_request_id()));
        std::fs::create_dir_all(&root).unwrap();
        let socket = root.join("desktop-agent.sock");
        let listener = UnixListener::bind(&socket).unwrap();
        let server = std::thread::spawn(move || {
            let status = format!(
                "{{\"agentProtocol\":3,\"agentPid\":{},\"sessionId\":\"owner-session\"}}\n",
                std::process::id()
            );
            let mut status_requests = 0usize;
            let mut inputs = Vec::new();
            while inputs.len() < 2 {
                let (stream, _) = listener.accept().unwrap();
                let mut line = String::new();
                BufReader::new(stream.try_clone().unwrap())
                    .read_line(&mut line)
                    .unwrap();
                let request: Value = serde_json::from_str(&line).unwrap();
                match request["action"].as_str().unwrap_or_default() {
                    "status" => {
                        status_requests += 1;
                        stream
                            .try_clone()
                            .unwrap()
                            .write_all(status.as_bytes())
                            .unwrap();
                    }
                    "owner-input" => {
                        stream
                            .try_clone()
                            .unwrap()
                            .write_all(b"{\"sent\":true}\n")
                            .unwrap();
                        inputs.push(request);
                    }
                    other => panic!("unexpected owner-input desktop action {other}"),
                }
            }
            (status_requests, inputs)
        });
        let proxy =
            DesktopProxy::new(socket).with_manager(std::env::current_exe().unwrap(), root.clone());
        for _ in 0..2 {
            let result = proxy
                .owner_input(
                    json!({"action":"pointer-double-click","x":0.25,"y":0.75,"button":"left"}),
                    "webrtc-test-session",
                )
                .unwrap();
            assert_eq!(result["sent"], true);
        }
        assert!(proxy.arbiter.user_holds_control());
        let (status_requests, inputs) = server.join().unwrap();
        assert_eq!(
            status_requests, 1,
            "the realtime session id must be reused instead of adding a status round trip per input"
        );
        assert_eq!(inputs.len(), 2);
        let request = &inputs[0];
        assert_eq!(request["action"], "owner-input");
        assert_eq!(request["value"]["sessionId"], "owner-session");
        assert_eq!(request["value"]["action"], "pointer-double-click");
        assert_eq!(request["value"]["verifyFocus"], false);
        assert!(request["value"].get("app").is_none());
        assert!(request["value"].get("task").is_none());
        assert!(request["value"].get("marble").is_none());
        assert_eq!(inputs[1], inputs[0]);
        let _ = std::fs::remove_dir_all(root);
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn owner_input_retries_once_after_a_pre_injection_session_replacement() {
        use std::io::{BufRead, BufReader, Write};
        use std::os::unix::net::UnixListener;

        let root =
            std::env::temp_dir().join(format!("marble-owner-retry-{}", crate::next_request_id()));
        std::fs::create_dir_all(&root).unwrap();
        let socket = root.join("s");
        let listener = UnixListener::bind(&socket).unwrap();
        let server = std::thread::spawn(move || {
            let mut status_requests = 0usize;
            let mut inputs = Vec::new();
            while inputs.len() < 2 {
                let (stream, _) = listener.accept().unwrap();
                let mut line = String::new();
                BufReader::new(stream.try_clone().unwrap())
                    .read_line(&mut line)
                    .unwrap();
                let request: Value = serde_json::from_str(&line).unwrap();
                match request["action"].as_str().unwrap_or_default() {
                    "status" => {
                        status_requests += 1;
                        let session = if status_requests == 1 {
                            "session-old"
                        } else {
                            "session-new"
                        };
                        let status = format!(
                            "{{\"agentProtocol\":3,\"agentPid\":{},\"sessionId\":\"{session}\"}}\n",
                            std::process::id()
                        );
                        stream
                            .try_clone()
                            .unwrap()
                            .write_all(status.as_bytes())
                            .unwrap();
                    }
                    "owner-input" => {
                        if inputs.is_empty() {
                            stream
                                .try_clone()
                                .unwrap()
                                .write_all(b"{\"error\":\"The managed desktop session changed; call desktop_status and observe again\"}\n")
                                .unwrap();
                        } else {
                            stream
                                .try_clone()
                                .unwrap()
                                .write_all(b"{\"sent\":true}\n")
                                .unwrap();
                        }
                        inputs.push(request);
                    }
                    other => panic!("unexpected owner-input retry action {other}"),
                }
            }
            (status_requests, inputs)
        });
        let proxy =
            DesktopProxy::new(socket).with_manager(std::env::current_exe().unwrap(), root.clone());
        let result = proxy
            .owner_input(
                json!({"action":"key-tap","key":"Enter"}),
                "webrtc-test-session",
            )
            .unwrap();
        assert_eq!(result["sent"], true);
        let (status_requests, inputs) = server.join().unwrap();
        assert_eq!(status_requests, 2);
        assert_eq!(inputs.len(), 2);
        assert_eq!(inputs[0]["value"]["sessionId"], "session-old");
        assert_eq!(inputs[1]["value"]["sessionId"], "session-new");
        assert_eq!(inputs[0]["value"]["key"], "Enter");
        assert_eq!(inputs[1]["value"]["key"], "Enter");
        let _ = std::fs::remove_dir_all(root);
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn desktop_actions_proxy_to_the_agent_socket_without_scope_metadata() {
        use std::io::{BufRead, BufReader, Write};
        use std::os::unix::net::UnixListener;

        let root =
            std::env::temp_dir().join(format!("marble-desktop-proxy-{}", crate::next_request_id()));
        std::fs::create_dir_all(&root).unwrap();
        let socket = root.join("desktop-agent.sock");
        let listener = UnixListener::bind(&socket).unwrap();
        let server = std::thread::spawn(move || {
            // The proxy now attaches to the managed desktop before dispatching:
            // it probes agent status until the session id appears, then sends
            // the action. Answer every status probe as a current protocol-3
            // agent (the test process is not a private agent binary, so the
            // proxy treats it as adoptable) and return the input request.
            let status = format!(
                "{{\"agentProtocol\":3,\"agentPid\":{},\"sessionId\":\"session-current\"}}\n",
                std::process::id()
            );
            for _ in 0..8 {
                let (stream, _) = listener.accept().unwrap();
                let mut line = String::new();
                BufReader::new(stream.try_clone().unwrap())
                    .read_line(&mut line)
                    .unwrap();
                let request: Value = serde_json::from_str(&line).unwrap();
                match request["action"].as_str().unwrap_or_default() {
                    "status" => {
                        stream
                            .try_clone()
                            .unwrap()
                            .write_all(status.as_bytes())
                            .unwrap();
                    }
                    "input" => {
                        assert_eq!(request["value"]["sessionId"], "session-current");
                        stream.try_clone().unwrap().write_all(b"{}\n").unwrap();
                        return request;
                    }
                    other => panic!("unexpected desktop action {other}"),
                }
            }
            panic!("the input action never reached the agent");
        });
        let proxy = DesktopProxy::new(socket.clone())
            .with_manager(std::env::current_exe().unwrap(), root.clone());
        let scope = ToolScope::new("conversation", "task");
        let result = proxy.execute(
            "lead",
            &scope,
            &root,
            DESKTOP_INPUT,
            &json!({
                "action":"pointer-click",
                "x":0.5,
                "y":0.5,
                "button":"left",
                "app":"Firefox"
            }),
        );
        assert!(!result.is_error);
        let request = server.join().unwrap();
        assert_eq!(request["action"], "input");
        assert_eq!(request["value"]["action"], "pointer-click");
        assert_eq!(request["value"]["app"], "Firefox");
        let _ = std::fs::remove_dir_all(root);
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn desktop_screenshot_is_attached_and_saved_under_the_workspace() {
        use std::io::{BufRead, BufReader, Write};
        use std::os::unix::net::UnixListener;

        let root = std::env::temp_dir().join(format!(
            "marble-desktop-screenshot-{}",
            crate::next_request_id()
        ));
        std::fs::create_dir_all(&root).unwrap();
        let socket = root.join("desktop-agent.sock");
        let listener = UnixListener::bind(&socket).unwrap();
        let server = std::thread::spawn(move || {
            // Answer the attach-time status probes as a current protocol-3
            // agent until the screenshot's frame request arrives.
            let status = format!(
                "{{\"agentProtocol\":3,\"agentPid\":{},\"sessionId\":\"session-7\"}}\n",
                std::process::id()
            );
            for _ in 0..8 {
                let (stream, _) = listener.accept().unwrap();
                let mut line = String::new();
                BufReader::new(stream.try_clone().unwrap())
                    .read_line(&mut line)
                    .unwrap();
                match serde_json::from_str::<Value>(&line).unwrap()["action"]
                    .as_str()
                    .unwrap_or_default()
                {
                    "status" => {
                        stream
                            .try_clone()
                            .unwrap()
                            .write_all(status.as_bytes())
                            .unwrap();
                    }
                    "frame" => {
                        stream
                            .try_clone()
                            .unwrap()
                            .write_all(b"{\"jpeg\":\"/9j/2Q==\"}\n")
                            .unwrap();
                        return;
                    }
                    other => panic!("unexpected desktop action {other}"),
                }
            }
            panic!("the frame action never reached the agent");
        });
        let proxy =
            DesktopProxy::new(socket).with_manager(std::env::current_exe().unwrap(), root.clone());
        let outcome = proxy.execute(
            "lead",
            &ToolScope::new("conversation", "task"),
            &root,
            DESKTOP_SCREENSHOT,
            &json!({"sessionId":"session-7"}),
        );
        assert!(!outcome.is_error);
        assert_eq!(outcome.images.len(), 1);
        assert!(outcome.text.contains(".gc-artifacts/desktop/desktop-"));
        assert!(
            std::fs::read_dir(root.join(".gc-artifacts/desktop"))
                .unwrap()
                .next()
                .is_some()
        );
        server.join().unwrap();
        let _ = std::fs::remove_dir_all(root);
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn desktop_wait_attaches_the_frame_without_inlining_pixels() {
        use std::io::{BufRead, BufReader, Write};
        use std::os::unix::net::UnixListener;

        let root =
            std::env::temp_dir().join(format!("marble-desktop-wait-{}", crate::next_request_id()));
        std::fs::create_dir_all(&root).unwrap();
        let socket = root.join("desktop-agent.sock");
        let listener = UnixListener::bind(&socket).unwrap();
        let server = std::thread::spawn(move || {
            // The attach path probes status before the wait itself reads the
            // pre-frame sequence, so answer every status probe as a current
            // protocol-3 agent until the frame request arrives.
            let status = format!(
                "{{\"agentProtocol\":3,\"agentPid\":{},\"sessionId\":\"session-9\",\"frameSeq\":1}}\n",
                std::process::id()
            );
            for _ in 0..8 {
                let Ok((stream, _)) = listener.accept() else {
                    return;
                };
                let mut line = String::new();
                if BufReader::new(stream.try_clone().unwrap())
                    .read_line(&mut line)
                    .is_err()
                {
                    return;
                }
                let action = serde_json::from_str::<Value>(&line).unwrap_or_default()["action"]
                    .as_str()
                    .unwrap_or_default()
                    .to_owned();
                let response = match action.as_str() {
                    "status" => status.clone().into_bytes(),
                    "frame" => b"{\"seq\":2,\"jpeg\":\"/9j/2Q==\"}\n".to_vec(),
                    other => panic!("unexpected desktop action {other}"),
                };
                if stream.try_clone().unwrap().write_all(&response).is_err() {
                    return;
                }
                if action == "frame" {
                    return;
                }
            }
        });
        let proxy =
            DesktopProxy::new(socket).with_manager(std::env::current_exe().unwrap(), root.clone());
        let outcome = proxy.execute(
            "lead",
            &ToolScope::new("conversation", "task"),
            &root,
            DESKTOP_WAIT,
            &json!({"sessionId":"session-9"}),
        );
        assert!(!outcome.is_error, "{}", outcome.text);
        assert_eq!(outcome.images.len(), 1);
        // The pixels leave the transcript as an image attachment only: the base64
        // frame must never stay in the text the model re-reads on later turns.
        assert!(!outcome.text.contains("jpeg"), "{}", outcome.text);
        assert!(outcome.text.contains(".gc-artifacts/desktop/desktop-"));
        server.join().unwrap();
        let _ = std::fs::remove_dir_all(root);
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn focused_app_uses_the_core_status_session_and_focused_window_shape() {
        use std::io::{BufRead, BufReader, Write};
        use std::os::unix::net::UnixListener;

        let root =
            std::env::temp_dir().join(format!("marble-desktop-focus-{}", crate::next_request_id()));
        std::fs::create_dir_all(&root).unwrap();
        let socket = root.join("desktop-agent.sock");
        let listener = UnixListener::bind(&socket).unwrap();
        let server = std::thread::spawn(move || {
            let (stream, _) = listener.accept().unwrap();
            let mut status = String::new();
            BufReader::new(stream.try_clone().unwrap())
                .read_line(&mut status)
                .unwrap();
            assert_eq!(
                serde_json::from_str::<Value>(&status).unwrap()["action"],
                "status"
            );
            stream
                .try_clone()
                .unwrap()
                .write_all(b"{\"sessionId\":\"session-focus\"}\n")
                .unwrap();
            drop(stream);
            let (stream, _) = listener.accept().unwrap();
            let mut windows = String::new();
            BufReader::new(stream.try_clone().unwrap())
                .read_line(&mut windows)
                .unwrap();
            let request: Value = serde_json::from_str(&windows).unwrap();
            assert_eq!(request["action"], "windows");
            assert_eq!(request["value"]["sessionId"], "session-focus");
            stream
                .try_clone()
                .unwrap()
                .write_all(b"{\"windows\":[{\"app\":\"Firefox\",\"focused\":true}]}\n")
                .unwrap();
        });
        let proxy = DesktopProxy::new(socket);
        assert_eq!(proxy.focused_app().as_deref(), Some("Firefox"));
        server.join().unwrap();
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn stream_is_bounded_to_four_viewers_until_released() {
        let proxy = DesktopProxy::new(PathBuf::from("/unused"));
        for _ in 0..MAX_DESKTOP_STREAM_VIEWERS {
            assert!(proxy.claim_stream());
        }
        assert!(!proxy.claim_stream());
        for _ in 0..MAX_DESKTOP_STREAM_VIEWERS {
            proxy.release_stream();
        }
        assert!(proxy.claim_stream());
        proxy.release_stream();
    }

    #[cfg(unix)]
    #[test]
    fn desktop_screenshots_cannot_escape_the_workspace_through_symlinks() {
        use std::os::unix::fs::symlink;
        let root = std::env::temp_dir().join(format!(
            "marble-desktop-artifact-{}",
            crate::next_request_id()
        ));
        let workspace = root.join("workspace");
        let outside = root.join("outside");
        std::fs::create_dir_all(&workspace).unwrap();
        std::fs::create_dir_all(&outside).unwrap();
        symlink(&outside, workspace.join(".gc-artifacts")).unwrap();
        assert!(save_screenshot(&workspace, b"image").is_err());
        assert_eq!(std::fs::read_dir(&outside).unwrap().count(), 0);
        let _ = std::fs::remove_dir_all(root);
    }

    /// End-to-end through the real wire: a genuine glass-core desktop
    /// supervisor serves its agent socket, and the Marble proxy's launch
    /// call must come back with a real window attributed to the entry that
    /// was launched — never to an unrelated window. Run with
    /// GLASS_MARBLE_DESKTOP_E2E=1 on a Linux host with xmessage installed.
    #[cfg(unix)]
    #[test]
    fn marble_desktop_launch_proves_a_real_window_end_to_end() {
        if std::env::var_os("GLASS_MARBLE_DESKTOP_E2E").as_deref()
            != Some(std::ffi::OsStr::new("1"))
        {
            return;
        }
        if !Path::new("/usr/bin/xmessage").is_file() {
            eprintln!("xmessage is not installed; skipping");
            return;
        }

        // Build the real supervisor binary once; an up-to-date build is a
        // no-op of about a second.
        let workspace_root = Path::new(env!("CARGO_MANIFEST_DIR"))
            .parent()
            .and_then(|path| path.parent())
            .expect("the crate lives in the workspace")
            .to_path_buf();
        let mut build = std::process::Command::new(env!("CARGO"));
        build
            .current_dir(&workspace_root)
            .args(["build", "-p", "glass-core", "--bin", "glass-core"])
            .stdin(std::process::Stdio::null());
        if let Ok(target) = std::env::var("CARGO_TARGET_DIR") {
            build.env("CARGO_TARGET_DIR", target);
        }
        let output = build.output().expect("cargo itself must start");
        assert!(
            output.status.success(),
            "building glass-core failed: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        let target_dir = std::env::var_os("CARGO_TARGET_DIR")
            .map(PathBuf::from)
            .unwrap_or_else(|| workspace_root.join("target"));
        let core_binary = target_dir.join("debug").join("glass-core");
        assert!(core_binary.is_file(), "glass-core binary missing");

        let root =
            std::env::temp_dir().join(format!("marble-desktop-e2e-{}", crate::next_request_id()));
        let data_home = root.join("xdg-data");
        let config_home = root.join("xdg-config");
        let workdir = root.join("workspace");
        std::fs::create_dir_all(&data_home).unwrap();
        std::fs::create_dir_all(config_home.join("glass-core")).unwrap();
        std::fs::create_dir_all(&workdir).unwrap();
        std::fs::write(
            config_home.join("glass-core").join("config.toml"),
            "provider = \"openai\"\nmodel = \"test\"\n",
        )
        .unwrap();

        // The production wiring: `glass-core connect --local` spawns the
        // gateway daemon that serves the desktop agent socket; the daemon
        // pid lands in connect.json. Same binary, same socket, same protocol
        // as a real Marble host.
        let status = std::process::Command::new(&core_binary)
            .args(["connect", "--local"])
            .env("XDG_DATA_HOME", &data_home)
            .env("XDG_CONFIG_HOME", &config_home)
            .env_remove("DISPLAY")
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .status()
            .expect("the connect command must run");
        assert!(status.success(), "connect --local failed: {status}");
        let connect_json = data_home.join("glass-core").join("connect.json");
        let gateway_pid = std::fs::read_to_string(&connect_json)
            .ok()
            .and_then(|text| serde_json::from_str::<serde_json::Value>(&text).ok())
            .and_then(|value| value["pid"].as_u64())
            .map(|pid| pid as u32);

        let socket = data_home.join("glass-core").join("desktop-agent.sock");
        let deadline = std::time::Instant::now() + Duration::from_secs(60);
        while !socket.exists() && std::time::Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(250));
        }
        assert!(socket.exists(), "the agent socket never appeared");

        // Start the managed desktop session through the raw socket, the way
        // the host deployment does, then wait until it is available.
        raw_agent_call(&socket, &json!({"action":"start"}));
        let session_deadline = std::time::Instant::now() + Duration::from_secs(60);
        loop {
            let status = raw_agent_call(&socket, &json!({"action":"status"}));
            if status["sessionId"].as_str().is_some() && status["available"] == true {
                break;
            }
            assert!(
                std::time::Instant::now() < session_deadline,
                "the managed desktop session never became available: {status}"
            );
            std::thread::sleep(Duration::from_millis(500));
        }

        // Find the managed session home and install the xmessage entry.
        let session_home = wait_for_session_home(&data_home, Duration::from_secs(30))
            .expect("the managed session home never appeared");
        let applications = session_home.join(".local/share/applications");
        std::fs::create_dir_all(&applications).unwrap();
        std::fs::write(
            applications.join("xmessage_xmessage.desktop"),
            "[Desktop Entry]\nType=Application\nName=XMessage Test\nExec=/usr/bin/xmessage -center hello\nStartupWMClass=XMessage\n",
        )
        .unwrap();

        let outcome = std::panic::catch_unwind(|| {
            let proxy = DesktopProxy::new(socket.clone());
            let scope = ToolScope {
                task_id: "e2e-task".into(),
                ..Default::default()
            };
            let status = proxy.execute("lead", &scope, &workdir, DESKTOP_STATUS, &json!({}));
            assert!(!status.is_error, "desktop_status failed: {status:?}");
            let launched = proxy.execute(
                "lead",
                &scope,
                &workdir,
                DESKTOP_LAUNCH_APP,
                &json!({"desktopEntryId":"xmessage_xmessage"}),
            );
            assert!(
                !launched.is_error,
                "the launch must succeed against a real desktop: {launched:?}"
            );
            let body = launched.text.clone();
            assert!(
                body.contains("\"verified\":true") || body.contains("verified"),
                "the launch result carries window verification: {body}"
            );
            assert!(
                body.contains("windowId"),
                "the launch result names a real window: {body}"
            );

            // The attribution race for real: an unrelated window maps during
            // the legitimate launch's verification window, and the result
            // must still name the legitimate application's window. The
            // legitimate app is a renamed xmessage copy behind a two-second
            // sleep, so the foreign window always maps first.
            let legit = root.join("legitmsg");
            std::fs::copy("/usr/bin/xmessage", &legit).unwrap();
            std::fs::write(
                applications.join("legitmsg_legitmsg.desktop"),
                format!(
                    "[Desktop Entry]\nType=Application\nName=Legit Msg\nExec=/bin/sh -c 'sleep 2; exec {} -center legit'\nStartupWMClass=legitmsg\n",
                    legit.display()
                ),
            )
            .unwrap();
            let status_body = proxy.execute("lead", &scope, &workdir, DESKTOP_STATUS, &json!({}));
            let status_json: serde_json::Value =
                serde_json::from_str(&status_body.text).unwrap_or(json!({}));
            let display = status_json["displayId"]
                .as_str()
                .map(str::to_owned)
                .expect("status names the display");
            let xauthority = session_home.join("Xauthority");
            let xauthority = if xauthority.exists() {
                xauthority
            } else {
                session_home
                    .parent()
                    .expect("session home has a parent")
                    .join("Xauthority")
            };
            let mut foreign = std::process::Command::new("/usr/bin/xmessage")
                .args(["-name", "foreigne2e", "-center", "foreign"])
                .env_clear()
                .env("DISPLAY", &display)
                .env("XAUTHORITY", &xauthority)
                .env("HOME", session_home)
                .env("PATH", "/usr/bin:/bin")
                .stdin(std::process::Stdio::null())
                .stdout(std::process::Stdio::null())
                .stderr(std::process::Stdio::null())
                .spawn()
                .expect("the foreign window client must start");
            let raced = proxy.execute(
                "lead",
                &scope,
                &workdir,
                DESKTOP_LAUNCH_APP,
                &json!({"desktopEntryId":"legitmsg_legitmsg"}),
            );
            let _ = foreign.kill();
            let _ = foreign.wait();
            assert!(
                !raced.is_error,
                "the raced launch must still succeed: {raced:?}"
            );
            let race_body = raced.text.clone();
            assert!(
                race_body.contains("legitmsg"),
                "attribution must name the launched application's class, not the unrelated window: {race_body}"
            );
            assert!(
                !race_body.contains("foreigne2e"),
                "the unrelated window must never verify the launch: {race_body}"
            );
        });

        if let Some(pid) = gateway_pid {
            let _ = std::process::Command::new("kill")
                .arg(pid.to_string())
                .status();
        }
        let _ = std::fs::remove_dir_all(&root);
        if let Err(payload) = outcome {
            std::panic::resume_unwind(payload);
        }
    }

    #[test]
    fn desktop_session_id_is_optional_in_every_tool_schema() {
        for tool in DesktopProxy::definitions() {
            let required = tool.input_schema["required"]
                .as_array()
                .cloned()
                .unwrap_or_default();
            assert!(
                !required.iter().any(|key| key == "sessionId"),
                "{} still requires sessionId",
                tool.name
            );
        }
    }

    #[test]
    fn launch_app_names_resolve_by_plain_language() {
        let entries = vec![
            (
                "org.gnome.TextEditor".to_string(),
                "Text Editor".to_string(),
            ),
            ("ghostty_ghostty".to_string(), "Ghostty".to_string()),
            ("chromium_chromium".to_string(), "Chromium".to_string()),
            ("firefox_firefox".to_string(), "Firefox".to_string()),
        ];
        assert_eq!(
            choose_launch_entry(&entries, "text editor").as_deref(),
            Some("org.gnome.TextEditor")
        );
        assert_eq!(
            choose_launch_entry(&entries, "terminal").as_deref(),
            Some("ghostty_ghostty")
        );
        assert_eq!(
            choose_launch_entry(&entries, "chromium").as_deref(),
            Some("chromium_chromium")
        );
        assert_eq!(choose_launch_entry(&entries, "not installed"), None);
    }

    #[test]
    fn input_step_aliases_normalize_to_wire_actions() {
        for (alias, expected) in [
            ("click", "pointer-click"),
            ("type", "text"),
            ("press", "key-tap"),
            ("key", "key-tap"),
        ] {
            let mut step = json!({"action":alias,"key":"Enter","text":"hello"});
            normalize_input_action(&mut step).unwrap();
            assert_eq!(step["action"], expected);
        }
        let mut chord = json!({"keys":["Control","t"],"verifyFocus":false});
        normalize_input_action(&mut chord).unwrap();
        assert_eq!(chord["action"], "key-chord");
        assert!(chord.get("verifyFocus").is_none());
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn batched_input_executes_in_order_and_waits_for_a_frame_watermark() {
        use std::io::{BufRead, BufReader, Write};
        use std::os::unix::net::UnixListener;

        let root =
            std::env::temp_dir().join(format!("marble-desktop-batch-{}", crate::next_request_id()));
        std::fs::create_dir_all(&root).unwrap();
        let socket = root.join("desktop-agent.sock");
        let listener = UnixListener::bind(&socket).unwrap();
        let requests = Arc::new(Mutex::new(Vec::new()));
        let server_requests = Arc::clone(&requests);
        let server = std::thread::spawn(move || {
            let status = format!(
                "{{\"agentProtocol\":3,\"agentPid\":{},\"sessionId\":\"session-batch\",\"frameSeq\":41}}\n",
                std::process::id()
            );
            for _ in 0..24 {
                let (stream, _) = listener.accept().unwrap();
                let mut line = String::new();
                BufReader::new(stream.try_clone().unwrap())
                    .read_line(&mut line)
                    .unwrap();
                let request: Value = serde_json::from_str(&line).unwrap();
                match request["action"].as_str().unwrap_or_default() {
                    "status" => {
                        stream
                            .try_clone()
                            .unwrap()
                            .write_all(status.as_bytes())
                            .unwrap();
                    }
                    "input" => {
                        server_requests
                            .lock()
                            .unwrap()
                            .push(request["value"].clone());
                        stream
                            .try_clone()
                            .unwrap()
                            .write_all(b"{\"sent\":true,\"lease\":\"agent\",\"focusedApp\":\"Text Editor\"}\n")
                            .unwrap();
                    }
                    "frame" => {
                        server_requests.lock().unwrap().push(request.clone());
                        stream
                            .try_clone()
                            .unwrap()
                            .write_all(b"{\"seq\":42,\"jpeg\":\"/9j/2Q==\"}\n")
                            .unwrap();
                        return;
                    }
                    other => panic!("unexpected desktop action {other}"),
                }
            }
            panic!("the frame action never reached the agent");
        });
        let proxy =
            DesktopProxy::new(socket).with_manager(std::env::current_exe().unwrap(), root.clone());
        let outcome = proxy.execute(
            "lead",
            &ToolScope::new("conversation", "task"),
            &root,
            DESKTOP_INPUT,
            &json!({
                "steps":[
                    {"action":"click","x":0.4,"y":0.5},
                    {"action":"type","text":"hello"},
                    {"action":"press","key":"Enter"}
                ],
                "thenScreenshot":true
            }),
        );
        assert!(!outcome.is_error, "{}", outcome.text);
        assert_eq!(outcome.images.len(), 1);
        server.join().unwrap();
        let requests = requests.lock().unwrap();
        let inputs = requests
            .iter()
            .filter(|request| request.get("action").is_some() && request["action"] != "frame")
            .collect::<Vec<_>>();
        assert_eq!(inputs.len(), 3, "{requests:?}");
        assert_eq!(inputs[0]["action"], "pointer-click");
        assert_eq!(inputs[1]["action"], "text");
        assert_eq!(inputs[2]["action"], "key-tap");
        assert!(
            inputs
                .iter()
                .all(|input| input["sessionId"] == "session-batch")
        );
        let frame = requests
            .iter()
            .find(|request| request.get("after").is_some())
            .expect("frame watermark request");
        assert_eq!(frame["after"], 41);
        assert_eq!(frame["timeoutMs"], 300);
        let text: Value = serde_json::from_str(&outcome.text).unwrap();
        assert_eq!(text["stepCount"], 3);
        assert!(text["attachPath"].as_str().is_some());
        let _ = std::fs::remove_dir_all(root);
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn launch_response_read_retries_socket_timeout_without_reissuing() {
        use std::io::{BufReader, Read, Write};
        use std::os::unix::net::UnixStream;

        let (client, mut server) = UnixStream::pair().unwrap();
        client
            .set_read_timeout(Some(Duration::from_millis(20)))
            .unwrap();
        let writer = std::thread::spawn(move || {
            server.write_all(b"{\"ok\":").unwrap();
            std::thread::sleep(Duration::from_millis(40));
            server.write_all(b"true}\n").unwrap();
        });
        let mut reader = BufReader::new(client).take(1024);
        let mut response = String::new();
        read_agent_response_line(&mut reader, &mut response, 5).unwrap();
        writer.join().unwrap();
        assert_eq!(response, "{\"ok\":true}\n");
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn plain_language_launch_resolves_and_returns_a_fresh_frame() {
        use std::io::{BufRead, BufReader, Write};
        use std::os::unix::net::UnixListener;

        let root = std::env::temp_dir().join(format!(
            "marble-desktop-launch-{}",
            crate::next_request_id()
        ));
        std::fs::create_dir_all(&root).unwrap();
        let socket = root.join("desktop-agent.sock");
        let listener = UnixListener::bind(&socket).unwrap();
        let requests = Arc::new(Mutex::new(Vec::new()));
        let server_requests = Arc::clone(&requests);
        let server = std::thread::spawn(move || {
            let status = format!(
                "{{\"agentProtocol\":3,\"agentPid\":{},\"sessionId\":\"session-launch\",\"frameSeq\":50}}\n",
                std::process::id()
            );
            for _ in 0..24 {
                let (stream, _) = listener.accept().unwrap();
                let mut line = String::new();
                BufReader::new(stream.try_clone().unwrap())
                    .read_line(&mut line)
                    .unwrap();
                let request: Value = serde_json::from_str(&line).unwrap();
                match request["action"].as_str().unwrap_or_default() {
                    "status" => {
                        stream
                            .try_clone()
                            .unwrap()
                            .write_all(status.as_bytes())
                            .unwrap();
                    }
                    "launch_app" => {
                        server_requests
                            .lock()
                            .unwrap()
                            .push(request["value"].clone());
                        let response = if request["value"]["action"] == "list" {
                            json!({"applications":[
                                {"desktopEntryId":"org.gnome.TextEditor","name":"Text Editor"},
                                {"desktopEntryId":"ghostty_ghostty","name":"Ghostty"}
                            ]})
                        } else {
                            json!({"desktopEntryId":"org.gnome.TextEditor","verified":true,"focused":true,"windowId":"0x2000004"})
                        };
                        stream
                            .try_clone()
                            .unwrap()
                            .write_all(format!("{response}\n").as_bytes())
                            .unwrap();
                    }
                    "frame" => {
                        server_requests.lock().unwrap().push(request.clone());
                        stream
                            .try_clone()
                            .unwrap()
                            .write_all(b"{\"seq\":51,\"jpeg\":\"/9j/2Q==\"}\n")
                            .unwrap();
                        return;
                    }
                    other => panic!("unexpected desktop action {other}"),
                }
            }
            panic!("the frame action never reached the agent");
        });
        let proxy =
            DesktopProxy::new(socket).with_manager(std::env::current_exe().unwrap(), root.clone());
        let outcome = proxy.execute(
            "lead",
            &ToolScope::new("conversation", "task"),
            &root,
            DESKTOP_LAUNCH_APP,
            &json!({"app":"text editor"}),
        );
        assert!(!outcome.is_error, "{}", outcome.text);
        assert_eq!(outcome.images.len(), 1);
        server.join().unwrap();
        let requests = requests.lock().unwrap();
        let launch = requests
            .iter()
            .find(|request| request["action"] == "launch")
            .expect("launch request");
        assert_eq!(launch["desktopEntryId"], "org.gnome.TextEditor");
        assert!(launch.get("app").is_none());
        let frame = requests
            .iter()
            .find(|request| request.get("after").is_some())
            .expect("fresh frame request");
        assert_eq!(frame["after"], 50);
        let text: Value = serde_json::from_str(&outcome.text).unwrap();
        assert_eq!(text["focused"], true);
        assert_eq!(text["windowId"], "0x2000004");
        assert!(text["attachPath"].as_str().is_some());
        let _ = std::fs::remove_dir_all(root);
    }

    #[cfg(unix)]
    fn raw_agent_call(socket: &Path, request: &serde_json::Value) -> serde_json::Value {
        use std::io::{BufRead, BufReader, Write};
        use std::os::unix::net::UnixStream;
        let mut stream = UnixStream::connect(socket).expect("agent socket connects");
        stream
            .set_read_timeout(Some(Duration::from_secs(30)))
            .unwrap();
        serde_json::to_writer(&mut stream, request).unwrap();
        stream.write_all(b"\n").unwrap();
        let mut line = String::new();
        let _ = BufReader::new(stream).read_line(&mut line);
        serde_json::from_str(&line).unwrap_or(serde_json::Value::Null)
    }

    #[cfg(unix)]
    fn wait_for_session_home(data_home: &Path, within: Duration) -> Option<PathBuf> {
        let deadline = std::time::Instant::now() + within;
        while std::time::Instant::now() < deadline {
            if let Some(home) = find_session_home(data_home) {
                return Some(home);
            }
            std::thread::sleep(Duration::from_millis(300));
        }
        None
    }

    #[cfg(unix)]
    fn find_session_home(root: &Path) -> Option<PathBuf> {
        walkdir_shallow(root, 6)
            .into_iter()
            .find(|depth| depth.file_name() == Some(std::ffi::OsStr::new("home")) && depth.is_dir())
    }

    #[cfg(unix)]
    fn walkdir_shallow(root: &Path, depth: usize) -> Vec<PathBuf> {
        let mut out = Vec::new();
        let mut frontier = vec![root.to_path_buf()];
        for _ in 0..depth {
            let mut next = Vec::new();
            for directory in frontier {
                if let Ok(entries) = std::fs::read_dir(&directory) {
                    for entry in entries.flatten() {
                        let path = entry.path();
                        out.push(path.clone());
                        if path.is_dir() && !path.is_symlink() {
                            next.push(path);
                        }
                    }
                }
            }
            frontier = next;
        }
        out
    }
}
