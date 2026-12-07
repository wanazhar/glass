use crate::tools::{ToolOutcome, ToolScope};
use glass_runtime_client::ToolDefinition;
use serde_json::{Value, json};
use std::collections::VecDeque;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Condvar, Mutex};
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
const DESKTOP_STREAM_FRAME_INTERVAL: Duration = Duration::from_millis(500);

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
    needs_user: Option<(String, String, String)>,
}

#[derive(Debug, Default)]
pub struct DesktopArbiter {
    state: Mutex<ArbiterState>,
}

impl DesktopArbiter {
    pub fn request(&self, marble: &str, task: &str) -> bool {
        let mut state = self.state.lock().unwrap_or_else(|error| error.into_inner());
        expire_owner(&mut state);
        if state.user_holds_control {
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
        let mut state = self.state.lock().unwrap_or_else(|error| error.into_inner());
        state.user_holds_control = true;
        state.owner = None;
        state.needs_user = None;
    }

    pub fn give_back(&self) {
        let mut state = self.state.lock().unwrap_or_else(|error| error.into_inner());
        state.user_holds_control = false;
        state.needs_user = None;
        advance_queue(&mut state);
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
        let state = self.state.lock().unwrap_or_else(|error| error.into_inner());
        state.user_holds_control.then(operation)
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
    if !state.user_holds_control && state.owner.is_none() {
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

#[derive(Debug)]
pub struct DesktopProxy {
    socket: PathBuf,
    pub arbiter: Arc<DesktopArbiter>,
    stream_hub: Arc<DesktopStreamHub>,
}

impl DesktopProxy {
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

    pub fn new(socket: PathBuf) -> Self {
        Self {
            socket,
            arbiter: Arc::new(DesktopArbiter::default()),
            stream_hub: Arc::new(DesktopStreamHub::default()),
        }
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
                json!({"type":"object","properties":{"sessionId":{"type":"string"}},"required":["sessionId"],"additionalProperties":false}),
            ),
            (
                DESKTOP_OBSERVE,
                "Read visible desktop controls and text.",
                json!({"type":"object","properties":{"sessionId":{"type":"string"},"query":{"type":"string"}},"required":["sessionId"],"additionalProperties":false}),
            ),
            (
                DESKTOP_ACT,
                "Act on a visible desktop control.",
                json!({"type":"object","properties":{"sessionId":{"type":"string"},"revision":{"type":"integer","minimum":1},"targetId":{"type":"string"},"action":{"type":"string","enum":["click","focus","set_text"]},"text":{"type":"string"},"app":{"type":"string"}},"required":["sessionId","revision","targetId","action"],"additionalProperties":false}),
            ),
            (
                DESKTOP_INPUT,
                "Send one input event to the desktop.",
                json!({"type":"object","properties":{"sessionId":{"type":"string"},"action":{"type":"string","enum":["pointer-move","pointer-button","pointer-click","pointer-double-click","pointer-triple-click","pointer-drag","key","key-tap","key-chord","text","paste","scroll"]},"x":{"type":"number","minimum":0,"maximum":1},"y":{"type":"number","minimum":0,"maximum":1},"toX":{"type":"number","minimum":0,"maximum":1},"toY":{"type":"number","minimum":0,"maximum":1},"button":{"type":"string","enum":["left","middle","right"]},"pressed":{"type":"boolean"},"key":{"type":"string"},"keys":{"type":"array","items":{"type":"string"}},"text":{"type":"string"},"deltaX":{"type":"number","minimum":-800,"maximum":800},"deltaY":{"type":"number","minimum":-800,"maximum":800},"app":{"type":"string"}},"required":["sessionId","action"],"additionalProperties":false}),
            ),
            (
                DESKTOP_LAUNCH_APP,
                "Launch an installed desktop application.",
                json!({"type":"object","properties":{"sessionId":{"type":"string"},"desktopEntryId":{"type":"string"}},"required":["sessionId","desktopEntryId"],"additionalProperties":false}),
            ),
            (
                DESKTOP_WINDOWS,
                "List visible desktop windows.",
                json!({"type":"object","properties":{"sessionId":{"type":"string"}},"required":["sessionId"],"additionalProperties":false}),
            ),
            (
                DESKTOP_WAIT,
                "Wait for a desktop frame to change.",
                json!({"type":"object","properties":{"sessionId":{"type":"string"},"timeoutMs":{"type":"integer"}},"required":["sessionId"],"additionalProperties":false}),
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
        if let Some(object) = forwarded.as_object_mut() {
            object.remove("app");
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
            DESKTOP_INPUT => self.call("input", forwarded.clone()),
            DESKTOP_LAUNCH_APP => self.call(
                "launch_app",
                json!({"action":"launch","sessionId":forwarded["sessionId"],"desktopEntryId":forwarded["desktopEntryId"]}),
            ),
            DESKTOP_WINDOWS => self.call(
                "windows",
                json!({"action":"list","sessionId":forwarded["sessionId"]}),
            ),
            DESKTOP_WAIT => self.wait_for_frame(&forwarded),
            _ => return ToolOutcome::error(format!("unknown desktop tool {name}")),
        };
        match outcome {
            Ok(mut result) => {
                let mut screenshot = None;
                if name == DESKTOP_SCREENSHOT {
                    let Some(encoded) = result["jpeg"].as_str() else {
                        return ToolOutcome::error("Desktop screenshot returned no JPEG frame");
                    };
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
                    result["path"] = json!(path.to_string_lossy().to_string());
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

    fn call(&self, action: &str, value: Value) -> Result<Value, String> {
        #[cfg(target_os = "linux")]
        {
            use std::io::{BufRead, BufReader, Read, Write};
            use std::os::unix::net::UnixStream;
            let mut stream = UnixStream::connect(&self.socket)
                .map_err(|error| format!("Desktop agent unavailable: {error}"))?;
            stream
                .set_read_timeout(Some(Duration::from_secs(15)))
                .map_err(|error| error.to_string())?;
            stream
                .set_write_timeout(Some(Duration::from_secs(15)))
                .map_err(|error| error.to_string())?;
            let request = if action == "frame" {
                json!({"action":action,"sessionId":value["sessionId"]})
            } else {
                json!({"action":action,"value":value})
            };
            serde_json::to_writer(&mut stream, &request).map_err(|error| error.to_string())?;
            stream.write_all(b"\n").map_err(|error| error.to_string())?;
            let mut response = String::new();
            BufReader::new(stream)
                .take(16 * 1024 * 1024)
                .read_line(&mut response)
                .map_err(|error| error.to_string())?;
            let response: Value =
                serde_json::from_str(&response).map_err(|error| error.to_string())?;
            if let Some(error) = response["error"].as_str() {
                return Err(error.into());
            }
            Ok(response)
        }
        #[cfg(not(target_os = "linux"))]
        {
            let _ = (action, value);
            Err("No desktop on this host.".into())
        }
    }

    fn current_session_id(&self) -> Result<String, String> {
        let status = self.call("status", json!({}))?;
        status["sessionId"]
            .as_str()
            .filter(|session_id| !session_id.is_empty())
            .map(str::to_owned)
            .ok_or_else(|| "desktop session is unavailable".into())
    }

    pub fn request(&self, action: &str, value: Value) -> Result<Value, String> {
        self.call(action, value)
    }

    pub fn release_task(&self, task: &str) {
        self.arbiter.release_task(task);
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

    fn wait_for_frame(&self, arguments: &Value) -> Result<Value, String> {
        let session = arguments["sessionId"]
            .as_str()
            .ok_or("sessionId is required")?;
        let before = self.call("status", json!({}))?;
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
    let desktop = DesktopProxy {
        socket,
        arbiter: Arc::new(DesktopArbiter::default()),
        stream_hub: Arc::clone(&hub),
    };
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

        let frame = desktop.latest_frame_jpeg();
        let mut state = hub.state.lock().unwrap_or_else(|error| error.into_inner());
        if state.viewers == 0 {
            state.capture_running = false;
            state.latest_frame = None;
            hub.changed.notify_all();
            return;
        }
        match frame {
            Ok(frame) => {
                state.sequence = state.sequence.wrapping_add(1);
                state.latest_frame = Some(Arc::new(frame));
                state.capture_error = None;
            }
            Err(error) => state.capture_error = Some(error),
        }
        hub.changed.notify_all();
        drop(state);
        std::thread::sleep(DESKTOP_STREAM_FRAME_INTERVAL);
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

#[cfg(test)]
mod tests {
    use super::*;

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

    #[cfg(unix)]
    #[test]
    fn desktop_stream_fans_one_frame_out_to_two_simultaneous_viewers() {
        use std::io::{BufRead, BufReader, Write};
        use std::os::unix::net::UnixListener;
        use std::sync::Barrier;

        let root = std::env::temp_dir().join(format!(
            "marble-desktop-stream-{}",
            crate::next_request_id()
        ));
        std::fs::create_dir_all(&root).unwrap();
        let socket = root.join("desktop-agent.sock");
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
                    Some("frame") => json!({"jpeg":"/9j/2Q=="}),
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
    fn desktop_actions_proxy_to_the_agent_socket_without_scope_metadata() {
        use std::io::{BufRead, BufReader, Write};
        use std::os::unix::net::UnixListener;

        let root =
            std::env::temp_dir().join(format!("marble-desktop-proxy-{}", crate::next_request_id()));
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
                .write_all(b"{\"sessionId\":\"session-current\"}\n")
                .unwrap();
            drop(stream);
            let (stream, _) = listener.accept().unwrap();
            let mut line = String::new();
            BufReader::new(stream.try_clone().unwrap())
                .read_line(&mut line)
                .unwrap();
            let request: Value = serde_json::from_str(&line).unwrap();
            assert_eq!(request["value"]["sessionId"], "session-current");
            stream.try_clone().unwrap().write_all(b"{}\n").unwrap();
            request
        });
        let proxy = DesktopProxy::new(socket.clone());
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
        assert!(request["value"]["app"].is_null());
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
            let (stream, _) = listener.accept().unwrap();
            let mut status = String::new();
            BufReader::new(stream.try_clone().unwrap())
                .read_line(&mut status)
                .unwrap();
            stream
                .try_clone()
                .unwrap()
                .write_all(b"{\"sessionId\":\"session-7\"}\n")
                .unwrap();
            drop(stream);
            let (stream, _) = listener.accept().unwrap();
            let mut line = String::new();
            BufReader::new(stream.try_clone().unwrap())
                .read_line(&mut line)
                .unwrap();
            assert_eq!(
                serde_json::from_str::<Value>(&line).unwrap()["action"],
                "frame"
            );
            stream
                .try_clone()
                .unwrap()
                .write_all(b"{\"jpeg\":\"/9j/2Q==\"}\n")
                .unwrap();
        });
        let proxy = DesktopProxy::new(socket);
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
}
