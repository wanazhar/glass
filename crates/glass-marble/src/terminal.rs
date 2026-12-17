//! Owner-only live PTY terminals for Marble Activity.
//!
//! The registry owns the child process, bounded in-memory scrollback, input,
//! resize, and process-group shutdown for each terminal. PTY bytes are passed
//! only to authenticated websocket subscribers; they are never written to the
//! product transcript, diagnostics, or service logs.

use base64::Engine as _;
use portable_pty::{Child, CommandBuilder, MasterPty, PtySize, native_pty_system};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha1::{Digest, Sha1};
use std::collections::BTreeMap;
use std::ffi::OsString;
use std::io::{BufRead, BufReader, Read, Write};
use std::path::{Path, PathBuf};
use std::process::{ChildStdin, ChildStdout, Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, Weak, mpsc};
use std::time::{Duration, Instant};

use crate::events::EventBus;
use crate::worker::now_millis;

const MAX_TERMINALS: usize = 32;
const MAX_EXITED_TERMINALS: usize = 16;
const SCROLLBACK_BYTES: usize = 256 * 1024;
const OUTPUT_READ_BYTES: usize = 8 * 1024;
const SUBSCRIBER_QUEUE: usize = 128;
const MAX_TERMINAL_SUBSCRIBERS: usize = 16;
const MAX_TERMINAL_INPUT_BYTES: usize = 256 * 1024;
const MAX_WEBSOCKET_MESSAGE_BYTES: usize = 512 * 1024;
const MAX_WEBSOCKET_FRAME_BYTES: usize = MAX_WEBSOCKET_MESSAGE_BYTES + 1024;
const MAX_PTY_DIMENSION: u16 = 1000;
const WEBSOCKET_GUID: &str = "258EAFA5-E914-47DA-95CA-C5AB0DC85B11";

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TerminalSession {
    pub id: String,
    pub kind: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cli_session_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub marble_id: Option<String>,
    pub title: String,
    pub workspace: String,
    pub cols: u16,
    pub rows: u16,
    pub running: bool,
    pub active: bool,
    pub created_at: u64,
    pub updated_at: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ActivityFocusTarget {
    pub kind: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub terminal_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cli_session_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub desktop_session_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub browser_profile_id: Option<String>,
    pub updated_at: u64,
}

impl Default for ActivityFocusTarget {
    fn default() -> Self {
        Self {
            kind: "none".into(),
            terminal_id: None,
            cli_session_id: None,
            desktop_session_id: None,
            browser_profile_id: None,
            updated_at: 0,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ActivityPin {
    pub kind: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub terminal_id: Option<String>,
    pub by: String,
}

impl Default for ActivityPin {
    fn default() -> Self {
        Self {
            kind: "none".into(),
            terminal_id: None,
            by: "owner".into(),
        }
    }
}

#[derive(Debug, Clone)]
pub struct TerminalSpawn {
    pub title: String,
    pub workspace: PathBuf,
    pub marble_id: Option<String>,
    pub kind: String,
    pub cli_session_id: Option<String>,
    pub argv: Vec<OsString>,
    pub cols: u16,
    pub rows: u16,
}

impl TerminalSpawn {
    pub fn shell(workspace: impl Into<PathBuf>, marble_id: Option<String>) -> Self {
        let shell = std::env::var_os("SHELL")
            .filter(|shell| !shell.is_empty() && Path::new(shell).exists())
            .unwrap_or_else(|| OsString::from("/bin/sh"));
        Self {
            title: "Shell".into(),
            workspace: workspace.into(),
            marble_id,
            kind: "shell".into(),
            cli_session_id: None,
            argv: vec![shell, OsString::from("-i")],
            cols: 120,
            rows: 32,
        }
    }

    pub fn command(
        argv: Vec<OsString>,
        workspace: impl Into<PathBuf>,
        marble_id: Option<String>,
        kind: impl Into<String>,
    ) -> Self {
        Self {
            title: String::new(),
            workspace: workspace.into(),
            marble_id,
            kind: kind.into(),
            cli_session_id: None,
            argv,
            cols: 120,
            rows: 32,
        }
    }

    pub fn titled(mut self, title: impl Into<String>) -> Self {
        self.title = title.into();
        self
    }

    pub fn cli_session(mut self, id: impl Into<String>) -> Self {
        self.cli_session_id = Some(id.into());
        self
    }

    pub fn size(mut self, cols: u16, rows: u16) -> Self {
        self.cols = cols;
        self.rows = rows;
        self
    }
}

/// Metadata for one terminal backed by Herdr's writable terminal-session controller.
#[derive(Debug, Clone)]
pub struct HerdrTerminalSpawn {
    pub target: String,
    pub title: String,
    pub workspace: PathBuf,
    pub marble_id: Option<String>,
    pub kind: String,
    pub cli_session_id: Option<String>,
    pub cols: u16,
    pub rows: u16,
    pub initial_scrollback: Vec<u8>,
}

impl HerdrTerminalSpawn {
    pub fn new(
        target: impl Into<String>,
        workspace: impl Into<PathBuf>,
        marble_id: Option<String>,
        kind: impl Into<String>,
    ) -> Self {
        Self {
            target: target.into(),
            title: String::new(),
            workspace: workspace.into(),
            marble_id,
            kind: kind.into(),
            cli_session_id: None,
            cols: 120,
            rows: 32,
            initial_scrollback: Vec::new(),
        }
    }

    pub fn titled(mut self, title: impl Into<String>) -> Self {
        self.title = title.into();
        self
    }

    pub fn cli_session(mut self, id: impl Into<String>) -> Self {
        self.cli_session_id = Some(id.into());
        self
    }

    pub fn size(mut self, cols: u16, rows: u16) -> Self {
        self.cols = cols;
        self.rows = rows;
        self
    }

    pub fn seed_scrollback(mut self, bytes: Vec<u8>) -> Self {
        self.initial_scrollback = bytes;
        self
    }
}

#[derive(Debug, Clone)]
pub struct TerminalError {
    code: &'static str,
    message: String,
}

impl TerminalError {
    fn new(code: &'static str, message: impl Into<String>) -> Self {
        Self {
            code,
            message: message.into(),
        }
    }

    pub fn code(&self) -> &'static str {
        self.code
    }

    pub fn message(&self) -> &str {
        &self.message
    }
}

impl std::fmt::Display for TerminalError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(&self.message)
    }
}

impl std::error::Error for TerminalError {}

#[derive(Debug, Clone)]
pub(crate) enum TerminalStreamEvent {
    Output { seq: u64, bytes: Vec<u8> },
    Exit { code: Option<u32>, at: u64 },
    Heartbeat,
}

#[derive(Debug)]
pub(crate) struct TerminalSubscription {
    pub terminal: TerminalSession,
    pub scrollback: Vec<u8>,
    pub exited: bool,
    pub exit_code: Option<u32>,
    pub receiver: mpsc::Receiver<TerminalStreamEvent>,
}

#[derive(Debug)]
struct TerminalShared {
    info: TerminalSession,
    scrollback: Vec<u8>,
    sequence: u64,
    exited: bool,
    exit_code: Option<u32>,
    output_eof: bool,
    subscribers: Vec<mpsc::SyncSender<TerminalStreamEvent>>,
}

enum TerminalBackend {
    Pty {
        writer: Mutex<Box<dyn Write + Send>>,
        master: Mutex<Box<dyn MasterPty + Send>>,
        child: Mutex<Box<dyn Child + Send + Sync>>,
        pid: Option<u32>,
    },
    Herdr {
        stdin: Mutex<ChildStdin>,
        child: Mutex<std::process::Child>,
    },
}

struct TerminalHandle {
    shared: Mutex<TerminalShared>,
    backend: TerminalBackend,
    manager: Weak<Mutex<TerminalManagerInner>>,
}

enum ChildWait {
    Running,
    Exited(Option<u32>),
}

impl std::fmt::Debug for TerminalHandle {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("TerminalHandle")
            .finish_non_exhaustive()
    }
}

impl TerminalHandle {
    fn lock_shared(&self) -> std::sync::MutexGuard<'_, TerminalShared> {
        self.shared
            .lock()
            .unwrap_or_else(|error| error.into_inner())
    }

    fn subscribe(&self) -> Result<TerminalSubscription, TerminalError> {
        let (sender, receiver) = mpsc::sync_channel(SUBSCRIBER_QUEUE);
        let mut shared = self.lock_shared();
        shared.subscribers.retain(|subscriber| {
            !matches!(
                subscriber.try_send(TerminalStreamEvent::Heartbeat),
                Err(mpsc::TrySendError::Disconnected(_))
            )
        });
        if shared.subscribers.len() >= MAX_TERMINAL_SUBSCRIBERS {
            return Err(TerminalError::new(
                "terminal_subscriber_capacity",
                "the terminal already has the maximum number of subscribers",
            ));
        }
        shared.subscribers.push(sender);
        Ok(TerminalSubscription {
            terminal: shared.info.clone(),
            scrollback: shared.scrollback.clone(),
            exited: shared.exited,
            exit_code: shared.exit_code,
            receiver,
        })
    }

    fn record_output(&self, bytes: &[u8]) {
        if bytes.is_empty() {
            return;
        }
        let mut shared = self.lock_shared();
        shared.sequence = shared.sequence.saturating_add(1);
        shared.scrollback.extend_from_slice(bytes);
        if shared.scrollback.len() > SCROLLBACK_BYTES {
            let excess = shared.scrollback.len() - SCROLLBACK_BYTES;
            shared.scrollback.drain(..excess);
        }
        shared.info.updated_at = now_millis();
        let event = TerminalStreamEvent::Output {
            seq: shared.sequence,
            bytes: bytes.to_vec(),
        };
        shared
            .subscribers
            .retain(|subscriber| subscriber.try_send(event.clone()).is_ok());
    }

    fn write_input(&self, bytes: &[u8]) -> Result<(), TerminalError> {
        if bytes.len() > MAX_TERMINAL_INPUT_BYTES {
            return Err(TerminalError::new(
                "terminal_input_too_large",
                "terminal input is larger than the accepted bound",
            ));
        }
        if !self.lock_shared().info.running {
            return Err(TerminalError::new(
                "terminal_not_running",
                "terminal is not running",
            ));
        }
        match &self.backend {
            TerminalBackend::Pty { writer, .. } => {
                let mut writer = writer.lock().unwrap_or_else(|error| error.into_inner());
                writer.write_all(bytes).map_err(|error| {
                    TerminalError::new(
                        "terminal_input_failed",
                        format!("terminal input failed: {error}"),
                    )
                })?;
                writer.flush().map_err(|error| {
                    TerminalError::new(
                        "terminal_input_failed",
                        format!("terminal input failed: {error}"),
                    )
                })?;
            }
            TerminalBackend::Herdr { stdin, .. } => {
                let command = json!({
                    "type":"terminal.input",
                    "bytes":base64::engine::general_purpose::STANDARD.encode(bytes),
                });
                let mut stdin = stdin.lock().unwrap_or_else(|error| error.into_inner());
                stdin
                    .write_all(command.to_string().as_bytes())
                    .and_then(|_| stdin.write_all(b"\n"))
                    .and_then(|_| stdin.flush())
                    .map_err(|error| {
                        TerminalError::new(
                            "terminal_input_failed",
                            format!("terminal input failed: {error}"),
                        )
                    })?;
            }
        }
        self.lock_shared().info.updated_at = now_millis();
        Ok(())
    }

    fn resize(&self, cols: u16, rows: u16) -> Result<TerminalSession, TerminalError> {
        if cols == 0 || rows == 0 || cols > MAX_PTY_DIMENSION || rows > MAX_PTY_DIMENSION {
            return Err(TerminalError::new(
                "invalid_terminal_size",
                "terminal dimensions must be between 1 and 1000",
            ));
        }
        match &self.backend {
            TerminalBackend::Pty { master, .. } => {
                master
                    .lock()
                    .unwrap_or_else(|error| error.into_inner())
                    .resize(PtySize {
                        rows,
                        cols,
                        pixel_width: 0,
                        pixel_height: 0,
                    })
                    .map_err(|error| {
                        TerminalError::new(
                            "terminal_resize_failed",
                            format!("terminal resize failed: {error}"),
                        )
                    })?;
            }
            TerminalBackend::Herdr { stdin, .. } => {
                let command = json!({"type":"terminal.resize","cols":cols,"rows":rows});
                let mut stdin = stdin.lock().unwrap_or_else(|error| error.into_inner());
                stdin
                    .write_all(command.to_string().as_bytes())
                    .and_then(|_| stdin.write_all(b"\n"))
                    .and_then(|_| stdin.flush())
                    .map_err(|error| {
                        TerminalError::new(
                            "terminal_resize_failed",
                            format!("terminal resize failed: {error}"),
                        )
                    })?;
            }
        }
        let mut shared = self.lock_shared();
        shared.info.cols = cols;
        shared.info.rows = rows;
        shared.info.updated_at = now_millis();
        Ok(shared.info.clone())
    }

    fn mark_output_eof(&self) {
        self.lock_shared().output_eof = true;
    }

    fn wait_for_output_eof(&self, timeout: Duration) {
        let deadline = Instant::now() + timeout;
        let mut last_sequence = self.lock_shared().sequence;
        let mut last_progress = Instant::now();
        loop {
            let (eof, sequence) = {
                let shared = self.lock_shared();
                (shared.output_eof, shared.sequence)
            };
            if eof {
                return;
            }
            let now = Instant::now();
            if sequence != last_sequence {
                last_sequence = sequence;
                last_progress = now;
            }
            if now >= deadline || now.duration_since(last_progress) >= Duration::from_millis(100) {
                return;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
    }

    fn mark_exit_after_output(&self, code: Option<u32>) {
        // The PTY reader can legitimately trail the process reaper. Let it
        // drain while it is still making progress so a client never sees
        // `exit` before output that the child had already written; the idle
        // bound keeps a background grandchild holding the PTY open from
        // hiding the exit indefinitely.
        self.wait_for_output_eof(Duration::from_secs(1));
        self.mark_exit(code);
    }

    fn poll_child_exit(&self) -> std::io::Result<ChildWait> {
        match &self.backend {
            TerminalBackend::Pty { child, .. } => {
                let mut child = child.lock().unwrap_or_else(|error| error.into_inner());
                match child.try_wait()? {
                    Some(status) => Ok(ChildWait::Exited(Some(status.exit_code()))),
                    None => Ok(ChildWait::Running),
                }
            }
            TerminalBackend::Herdr { child, .. } => {
                let mut child = child.lock().unwrap_or_else(|error| error.into_inner());
                match child.try_wait()? {
                    Some(status) => Ok(ChildWait::Exited(
                        status.code().and_then(|code| u32::try_from(code).ok()),
                    )),
                    None => Ok(ChildWait::Running),
                }
            }
        }
    }

    fn kill_child(&self) -> std::io::Result<()> {
        match &self.backend {
            TerminalBackend::Pty { child, .. } => child
                .lock()
                .unwrap_or_else(|error| error.into_inner())
                .kill(),
            TerminalBackend::Herdr { child, .. } => child
                .lock()
                .unwrap_or_else(|error| error.into_inner())
                .kill(),
        }
    }

    fn release_herdr_controller(&self) {
        let TerminalBackend::Herdr { stdin, .. } = &self.backend else {
            return;
        };
        let command = json!({"type":"terminal.release"});
        let mut stdin = stdin.lock().unwrap_or_else(|error| error.into_inner());
        let _ = stdin
            .write_all(command.to_string().as_bytes())
            .and_then(|_| stdin.write_all(b"\n"))
            .and_then(|_| stdin.flush());
    }

    fn wait_for_exit(&self, timeout: Duration) -> bool {
        let deadline = Instant::now() + timeout;
        loop {
            if self.lock_shared().exited {
                return true;
            }
            match self.poll_child_exit() {
                Ok(ChildWait::Exited(code)) => {
                    self.mark_exit_after_output(code);
                    return true;
                }
                Ok(ChildWait::Running) => {}
                Err(_) => {
                    self.mark_exit_after_output(None);
                    return true;
                }
            }
            if Instant::now() >= deadline {
                return false;
            }
            std::thread::sleep(Duration::from_millis(15));
        }
    }

    #[cfg(unix)]
    fn signal_process_group(&self, signal: i32) {
        let TerminalBackend::Pty { master, pid, .. } = &self.backend else {
            return;
        };
        let mut groups = Vec::new();
        if let Some(pid) = pid {
            groups.push(*pid as i32);
        }
        if let Some(pgid) = master
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .process_group_leader()
        {
            groups.push(pgid);
        }
        groups.sort_unstable();
        groups.dedup();
        for pgid in groups {
            // portable-pty starts the child in a new terminal session. Signal
            // both the shell's own group and the terminal's foreground group:
            // job-control shells put the foreground command in a group of its
            // own, and neither group may assume the other's members exited.
            unsafe {
                libc::kill(-pgid, signal);
            }
        }
    }

    fn stop(&self) -> Result<TerminalSession, TerminalError> {
        if self.lock_shared().exited {
            return Ok(self.lock_shared().info.clone());
        }
        if matches!(self.backend, TerminalBackend::Herdr { .. }) {
            // A Herdr controller is a detachable client of the real pane, not
            // the pane process itself. Release ownership first; killing the
            // bridge below is only the fallback for a stuck controller.
            self.release_herdr_controller();
            if self.wait_for_exit(Duration::from_millis(600)) {
                return Ok(self.lock_shared().info.clone());
            }
        } else {
            #[cfg(unix)]
            {
                for (signal, grace) in [
                    (libc::SIGINT, Duration::from_millis(250)),
                    (libc::SIGTERM, Duration::from_millis(500)),
                    (libc::SIGKILL, Duration::from_millis(500)),
                ] {
                    self.signal_process_group(signal);
                    if self.wait_for_exit(grace) {
                        return Ok(self.lock_shared().info.clone());
                    }
                }
            }
        }
        let kill_result = self.kill_child();
        if self.wait_for_exit(Duration::from_millis(700)) {
            return Ok(self.lock_shared().info.clone());
        }
        if let Err(error) = kill_result {
            return Err(TerminalError::new(
                "terminal_stop_failed",
                format!("terminal stop failed: {error}"),
            ));
        }
        self.mark_exit(None);
        Ok(self.lock_shared().info.clone())
    }

    fn mark_exit(&self, code: Option<u32>) {
        let terminal_id = {
            let mut shared = self.lock_shared();
            if shared.exited {
                return;
            }
            shared.exited = true;
            shared.exit_code = code;
            shared.info.running = false;
            shared.info.active = false;
            shared.info.updated_at = now_millis();
            let event = TerminalStreamEvent::Exit {
                code,
                at: shared.info.updated_at,
            };
            shared
                .subscribers
                .retain(|subscriber| subscriber.try_send(event.clone()).is_ok());
            shared.info.id.clone()
        };
        self.focus_after_exit(&terminal_id);
    }

    fn focus_after_exit(&self, terminal_id: &str) {
        let Some(manager) = self.manager.upgrade() else {
            return;
        };
        let (event, bus) = {
            let mut inner = manager.lock().unwrap_or_else(|error| error.into_inner());
            if inner.focus.terminal_id.as_deref() != Some(terminal_id) {
                return;
            }
            let mut replacement: Option<(u64, Arc<TerminalHandle>)> = None;
            for handle in inner.terminals.values() {
                let info = handle.lock_shared().info.clone();
                if !info.running {
                    continue;
                }
                if replacement
                    .as_ref()
                    .is_none_or(|(updated, _)| info.updated_at > *updated)
                {
                    replacement = Some((info.updated_at, Arc::clone(handle)));
                }
            }
            for handle in inner.terminals.values() {
                let active = replacement
                    .as_ref()
                    .is_some_and(|(_, next)| Arc::ptr_eq(next, handle));
                handle.lock_shared().info.active = active;
            }
            if let Some((_, next)) = replacement {
                let info = next.lock_shared().info.clone();
                inner.focus = ActivityFocusTarget {
                    kind: "terminal".into(),
                    terminal_id: Some(info.id.clone()),
                    cli_session_id: info.cli_session_id.clone(),
                    desktop_session_id: None,
                    browser_profile_id: None,
                    updated_at: now_millis(),
                };
                inner.active_marble_id = info.marble_id.clone();
            } else {
                inner.focus = ActivityFocusTarget {
                    updated_at: now_millis(),
                    ..ActivityFocusTarget::default()
                };
                inner.active_marble_id = None;
            }
            (activity_event(&inner), inner.events.clone())
        };
        bus.publish("", "", "activity.focus", event);
    }
}

#[derive(Debug)]
struct TerminalManagerInner {
    terminals: BTreeMap<String, Arc<TerminalHandle>>,
    focus: ActivityFocusTarget,
    active_marble_id: Option<String>,
    pin: ActivityPin,
    events: EventBus,
}

fn activity_event(inner: &TerminalManagerInner) -> Value {
    json!({
        "activeMarbleId": inner.active_marble_id,
        "focus": inner.focus,
        "pinned": inner.pin,
    })
}

fn valid_terminal_text(value: &str, max_chars: usize) -> String {
    value
        .chars()
        .filter(|character| !character.is_control())
        .take(max_chars)
        .collect()
}

fn valid_focus_token(value: &str, max_chars: usize) -> Option<String> {
    if value.is_empty() || value.chars().count() > max_chars || value.chars().any(char::is_control)
    {
        return None;
    }
    Some(value.to_string())
}

/// Shared runtime registry for terminals and Activity focus.
#[derive(Debug, Clone)]
pub struct TerminalManager {
    inner: Arc<Mutex<TerminalManagerInner>>,
    workspace: PathBuf,
}

impl TerminalManager {
    pub fn new(events: EventBus, workspace: impl Into<PathBuf>) -> Self {
        Self {
            inner: Arc::new(Mutex::new(TerminalManagerInner {
                terminals: BTreeMap::new(),
                focus: ActivityFocusTarget::default(),
                active_marble_id: None,
                pin: ActivityPin::default(),
                events,
            })),
            workspace: workspace.into(),
        }
    }

    pub fn workspace(&self) -> &Path {
        &self.workspace
    }

    /// Follow one marble's headed browser work. Browser automation is shown
    /// through the shared desktop surface, but the focus keeps the persistent
    /// profile identity so clients can tell browser work apart from direct
    /// desktop control.
    pub fn note_browser_activity(&self, marble_id: &str, browser_profile_id: Option<&str>) {
        self.note_external_focus("browser", marble_id, None, browser_profile_id);
    }

    /// Follow one marble's direct desktop work. The desktop session id is
    /// host metadata only; it never carries screen content or input.
    pub fn note_desktop_activity(&self, marble_id: &str, desktop_session_id: Option<&str>) {
        self.note_external_focus("desktop", marble_id, desktop_session_id, None);
    }

    fn note_external_focus(
        &self,
        kind: &str,
        marble_id: &str,
        desktop_session_id: Option<&str>,
        browser_profile_id: Option<&str>,
    ) {
        let Some(marble_id) = valid_focus_token(marble_id, 128) else {
            return;
        };
        let desktop_session_id = desktop_session_id.and_then(|id| valid_focus_token(id, 256));
        let browser_profile_id = browser_profile_id.and_then(|id| valid_focus_token(id, 128));
        let (event, bus) = {
            let mut inner = self.lock_inner();
            let unchanged = inner.focus.kind == kind
                && inner.focus.desktop_session_id == desktop_session_id
                && inner.focus.browser_profile_id == browser_profile_id
                && inner.active_marble_id.as_deref() == Some(marble_id.as_str());
            if unchanged {
                return;
            }
            for existing in inner.terminals.values() {
                existing.lock_shared().info.active = false;
            }
            inner.focus = ActivityFocusTarget {
                kind: kind.into(),
                terminal_id: None,
                cli_session_id: None,
                desktop_session_id,
                browser_profile_id,
                updated_at: now_millis(),
            };
            inner.active_marble_id = Some(marble_id);
            (activity_event(&inner), inner.events.clone())
        };
        bus.publish("", "", "activity.focus", event);
    }

    /// Translate semantic browser/desktop step events into Activity focus.
    /// The watcher is deliberately event-driven: it does not poll desktops,
    /// browsers, workspaces, or terminal contents.
    pub fn spawn_activity_focus_watcher(&self) -> Result<(), String> {
        let receiver = {
            let events = self.lock_inner().events.clone();
            events.subscribe()
        };
        let manager = self.clone();
        std::thread::Builder::new()
            .name("marble-activity-focus".into())
            .spawn(move || {
                while let Ok(event) = receiver.recv() {
                    let marble = event.data["marble"].as_str().unwrap_or_default();
                    match event.kind.as_str() {
                        "browser.step" => {
                            manager.note_browser_activity(marble, event.data["profile"].as_str())
                        }
                        "desktop.step" => {
                            manager.note_desktop_activity(marble, event.data["sessionId"].as_str())
                        }
                        _ => {}
                    }
                }
            })
            .map(|_| ())
            .map_err(|error| format!("could not start the Activity focus watcher: {error}"))
    }

    fn lock_inner(&self) -> std::sync::MutexGuard<'_, TerminalManagerInner> {
        self.inner.lock().unwrap_or_else(|error| error.into_inner())
    }

    fn check_terminal_slot(&self, cli_session_id: Option<&str>) -> Result<(), TerminalError> {
        let mut inner = self.lock_inner();
        inner.prune_exited();
        if inner.terminals.len() >= MAX_TERMINALS {
            return Err(TerminalError::new(
                "terminal_capacity_reached",
                "the host already runs the maximum number of terminals",
            ));
        }
        if cli_session_id.is_some_and(|id| inner.cli_session_in_use(id)) {
            return Err(TerminalError::new(
                "cli_session_conflict",
                "a terminal already exists for cliSessionId",
            ));
        }
        Ok(())
    }

    fn register_terminal(&self, handle: Arc<TerminalHandle>) -> Result<String, TerminalError> {
        let info = handle.lock_shared().info.clone();
        let terminal_id = info.id.clone();
        let (event, bus) = {
            let mut inner = self.lock_inner();
            inner.prune_exited();
            let capacity_reached = inner.terminals.len() >= MAX_TERMINALS;
            let cli_conflict = info
                .cli_session_id
                .as_deref()
                .is_some_and(|id| inner.cli_session_in_use(id));
            if capacity_reached || cli_conflict {
                let error = if capacity_reached {
                    TerminalError::new(
                        "terminal_capacity_reached",
                        "the host already runs the maximum number of terminals",
                    )
                } else {
                    TerminalError::new(
                        "cli_session_conflict",
                        "a terminal already exists for cliSessionId",
                    )
                };
                drop(inner);
                let _ = handle.stop();
                return Err(error);
            }
            for existing in inner.terminals.values() {
                existing.lock_shared().info.active = false;
            }
            if let Some(pinned_terminal_id) = inner.pin.terminal_id.clone()
                && pinned_terminal_id != terminal_id
                && inner
                    .terminals
                    .get(&pinned_terminal_id)
                    .is_some_and(|pinned| {
                        let pinned = pinned.lock_shared().info.clone();
                        pinned.cli_session_id.is_some()
                            && pinned.cli_session_id == info.cli_session_id
                    })
            {
                inner.pin.terminal_id = Some(terminal_id.clone());
            }
            inner
                .terminals
                .insert(terminal_id.clone(), Arc::clone(&handle));
            inner.focus = ActivityFocusTarget {
                kind: "terminal".into(),
                terminal_id: Some(terminal_id.clone()),
                cli_session_id: info.cli_session_id.clone(),
                desktop_session_id: None,
                browser_profile_id: None,
                updated_at: info.created_at,
            };
            inner.active_marble_id = info.marble_id.clone();
            (activity_event(&inner), inner.events.clone())
        };
        bus.publish("", "", "activity.focus", event);
        Ok(terminal_id)
    }

    fn cleanup_failed_thread_start(&self, handle: Arc<TerminalHandle>, terminal_id: &str) {
        let removed = {
            let mut inner = self.lock_inner();
            inner.terminals.remove(terminal_id).is_some()
        };
        if removed {
            handle.focus_after_exit(terminal_id);
        }
        let _ = handle.stop();
    }

    pub fn spawn(&self, mut spawn: TerminalSpawn) -> Result<TerminalSession, TerminalError> {
        if spawn.argv.is_empty()
            || spawn.argv.len() > 256
            || spawn.argv.iter().any(|argument| argument.len() > 16 * 1024)
        {
            return Err(TerminalError::new(
                "invalid_terminal_command",
                "terminal argv requires 1..=256 arguments of at most 16384 bytes",
            ));
        }
        if spawn.cols == 0
            || spawn.rows == 0
            || spawn.cols > MAX_PTY_DIMENSION
            || spawn.rows > MAX_PTY_DIMENSION
        {
            return Err(TerminalError::new(
                "invalid_terminal_size",
                "terminal dimensions must be between 1 and 1000",
            ));
        }
        let workspace = spawn.workspace.canonicalize().map_err(|error| {
            TerminalError::new(
                "invalid_workspace",
                format!("workspace is unavailable: {error}"),
            )
        })?;
        if !workspace.is_dir() {
            return Err(TerminalError::new(
                "invalid_workspace",
                "terminal workspace is not a directory",
            ));
        }
        let title = valid_terminal_text(&spawn.title, 80);
        let kind = valid_terminal_text(&spawn.kind, 32);
        if kind.is_empty() {
            return Err(TerminalError::new(
                "invalid_terminal_kind",
                "terminal kind is empty",
            ));
        }
        if spawn
            .cli_session_id
            .as_deref()
            .is_some_and(|id| id.is_empty() || id.len() > 128 || id.chars().any(char::is_control))
        {
            return Err(TerminalError::new(
                "invalid_cli_session",
                "cliSessionId is empty, too long, or contains control characters",
            ));
        }

        self.check_terminal_slot(spawn.cli_session_id.as_deref())?;

        let pair = native_pty_system()
            .openpty(PtySize {
                rows: spawn.rows,
                cols: spawn.cols,
                pixel_width: 0,
                pixel_height: 0,
            })
            .map_err(|error| {
                TerminalError::new("terminal_spawn_failed", format!("PTY open failed: {error}"))
            })?;
        let reader = pair.master.try_clone_reader().map_err(|error| {
            TerminalError::new(
                "terminal_spawn_failed",
                format!("terminal reader failed: {error}"),
            )
        })?;
        let writer = pair.master.take_writer().map_err(|error| {
            TerminalError::new(
                "terminal_spawn_failed",
                format!("terminal input failed: {error}"),
            )
        })?;
        let mut builder = CommandBuilder::from_argv(spawn.argv.clone());
        builder.cwd(workspace.as_os_str());
        builder.env("TERM", "xterm-256color");
        builder.env("COLORTERM", "truecolor");
        let child = pair.slave.spawn_command(builder).map_err(|error| {
            TerminalError::new(
                "terminal_spawn_failed",
                format!("terminal spawn failed: {error}"),
            )
        })?;
        let pid = child.process_id();

        let now = now_millis();
        let id = format!("terminal-{}", crate::next_request_id());
        let info = TerminalSession {
            id,
            kind,
            cli_session_id: spawn.cli_session_id.take(),
            marble_id: spawn.marble_id.take(),
            title: if title.is_empty() {
                spawn
                    .argv
                    .first()
                    .and_then(|argument| Path::new(argument).file_name())
                    .map(|name| name.to_string_lossy().into_owned())
                    .unwrap_or_else(|| "Terminal".into())
            } else {
                title
            },
            workspace: workspace.display().to_string(),
            cols: spawn.cols,
            rows: spawn.rows,
            running: true,
            active: true,
            created_at: now,
            updated_at: now,
        };
        let handle = Arc::new(TerminalHandle {
            shared: Mutex::new(TerminalShared {
                info: info.clone(),
                scrollback: Vec::new(),
                sequence: 0,
                exited: false,
                exit_code: None,
                output_eof: false,
                subscribers: Vec::new(),
            }),
            backend: TerminalBackend::Pty {
                writer: Mutex::new(writer),
                master: Mutex::new(pair.master),
                child: Mutex::new(child),
                pid,
            },
            manager: Arc::downgrade(&self.inner),
        });
        let terminal_id = self.register_terminal(Arc::clone(&handle))?;
        if let Err(error) = start_terminal_threads(Arc::clone(&handle), reader) {
            self.cleanup_failed_thread_start(handle, &terminal_id);
            return Err(error);
        }
        Ok(handle.lock_shared().info.clone())
    }

    pub fn spawn_herdr_control(
        &self,
        mut spawn: HerdrTerminalSpawn,
    ) -> Result<TerminalSession, TerminalError> {
        if spawn.target.is_empty()
            || spawn.target.len() > 256
            || spawn
                .target
                .chars()
                .any(|character| character.is_control() || character.is_whitespace())
        {
            return Err(TerminalError::new(
                "invalid_terminal_command",
                "Herdr terminal target is empty, too long, or contains whitespace",
            ));
        }
        if spawn.cols == 0
            || spawn.rows == 0
            || spawn.cols > MAX_PTY_DIMENSION
            || spawn.rows > MAX_PTY_DIMENSION
        {
            return Err(TerminalError::new(
                "invalid_terminal_size",
                "terminal dimensions must be between 1 and 1000",
            ));
        }
        let workspace = spawn.workspace.canonicalize().map_err(|error| {
            TerminalError::new(
                "invalid_workspace",
                format!("workspace is unavailable: {error}"),
            )
        })?;
        if !workspace.is_dir() {
            return Err(TerminalError::new(
                "invalid_workspace",
                "terminal workspace is not a directory",
            ));
        }
        let title = valid_terminal_text(&spawn.title, 80);
        let kind = valid_terminal_text(&spawn.kind, 32);
        if kind.is_empty() {
            return Err(TerminalError::new(
                "invalid_terminal_kind",
                "terminal kind is empty",
            ));
        }
        if spawn
            .cli_session_id
            .as_deref()
            .is_some_and(|id| id.is_empty() || id.len() > 128 || id.chars().any(char::is_control))
        {
            return Err(TerminalError::new(
                "invalid_cli_session",
                "cliSessionId is empty, too long, or contains control characters",
            ));
        }
        self.check_terminal_slot(spawn.cli_session_id.as_deref())?;

        let cols = spawn.cols.to_string();
        let rows = spawn.rows.to_string();
        let mut process = Command::new("herdr")
            .arg("terminal")
            .arg("session")
            .arg("control")
            .arg(&spawn.target)
            .arg("--takeover")
            .arg("--cols")
            .arg(&cols)
            .arg("--rows")
            .arg(&rows)
            .current_dir(&workspace)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .map_err(|error| {
                TerminalError::new(
                    "terminal_spawn_failed",
                    format!("Herdr terminal controller failed to start: {error}"),
                )
            })?;
        let stdout = process.stdout.take().ok_or_else(|| {
            TerminalError::new(
                "terminal_spawn_failed",
                "Herdr terminal controller stdout was unavailable",
            )
        })?;
        let stdin = process.stdin.take().ok_or_else(|| {
            TerminalError::new(
                "terminal_spawn_failed",
                "Herdr terminal controller stdin was unavailable",
            )
        })?;
        let initial_scrollback = std::mem::take(&mut spawn.initial_scrollback);
        let scrollback_start = initial_scrollback.len().saturating_sub(SCROLLBACK_BYTES);
        let initial_scrollback = initial_scrollback[scrollback_start..].to_vec();
        let initial_sequence = u64::from(!initial_scrollback.is_empty());
        let now = now_millis();
        let id = format!("terminal-{}", crate::next_request_id());
        let info = TerminalSession {
            id,
            kind,
            cli_session_id: spawn.cli_session_id.take(),
            marble_id: spawn.marble_id.take(),
            title: if title.is_empty() {
                "Terminal".into()
            } else {
                title
            },
            workspace: workspace.display().to_string(),
            cols: spawn.cols,
            rows: spawn.rows,
            running: true,
            active: true,
            created_at: now,
            updated_at: now,
        };
        let handle = Arc::new(TerminalHandle {
            shared: Mutex::new(TerminalShared {
                info: info.clone(),
                scrollback: initial_scrollback,
                sequence: initial_sequence,
                exited: false,
                exit_code: None,
                output_eof: false,
                subscribers: Vec::new(),
            }),
            backend: TerminalBackend::Herdr {
                stdin: Mutex::new(stdin),
                child: Mutex::new(process),
            },
            manager: Arc::downgrade(&self.inner),
        });
        let terminal_id = self.register_terminal(Arc::clone(&handle))?;
        if let Err(error) = start_herdr_terminal_threads(Arc::clone(&handle), stdout) {
            self.cleanup_failed_thread_start(handle, &terminal_id);
            return Err(error);
        }
        Ok(handle.lock_shared().info.clone())
    }

    pub fn list(&self) -> Vec<TerminalSession> {
        let inner = self.lock_inner();
        let mut terminals: Vec<_> = inner
            .terminals
            .values()
            .map(|handle| handle.lock_shared().info.clone())
            .collect();
        terminals.sort_by(|left, right| {
            right
                .active
                .cmp(&left.active)
                .then_with(|| right.running.cmp(&left.running))
                .then_with(|| right.updated_at.cmp(&left.updated_at))
                .then_with(|| right.id.cmp(&left.id))
        });
        terminals
    }

    pub(crate) fn subscribe(
        &self,
        terminal_id: Option<&str>,
        cli_session_id: Option<&str>,
    ) -> Result<TerminalSubscription, TerminalError> {
        if terminal_id.is_some() == cli_session_id.is_some() {
            return Err(TerminalError::new(
                "invalid_terminal_selector",
                "pass exactly one terminalId or cliSessionId",
            ));
        }
        let handle = {
            let inner = self.lock_inner();
            if let Some(id) = terminal_id {
                inner.terminals.get(id).cloned()
            } else {
                let cli_id = cli_session_id.unwrap_or_default();
                let mut best: Option<(TerminalSession, Arc<TerminalHandle>)> = None;
                for handle in inner.terminals.values() {
                    let info = handle.lock_shared().info.clone();
                    if info.cli_session_id.as_deref() != Some(cli_id) {
                        continue;
                    }
                    let replace = best.as_ref().is_none_or(|(current, _)| {
                        (info.running, info.updated_at, info.created_at, &info.id)
                            > (
                                current.running,
                                current.updated_at,
                                current.created_at,
                                &current.id,
                            )
                    });
                    if replace {
                        best = Some((info, Arc::clone(handle)));
                    }
                }
                best.map(|(_, handle)| handle)
            }
        };
        handle
            .ok_or_else(|| TerminalError::new("terminal_not_found", "terminal was not found"))
            .and_then(|handle| handle.subscribe())
    }

    pub fn get(&self, terminal_id: &str) -> Option<TerminalSession> {
        self.lock_inner()
            .terminals
            .get(terminal_id)
            .map(|handle| handle.lock_shared().info.clone())
    }

    pub fn write_input(&self, terminal_id: &str, bytes: &[u8]) -> Result<(), TerminalError> {
        self.handle(terminal_id)?.write_input(bytes)
    }

    pub fn resize(
        &self,
        terminal_id: &str,
        cols: u16,
        rows: u16,
    ) -> Result<TerminalSession, TerminalError> {
        self.handle(terminal_id)?.resize(cols, rows)
    }

    pub fn stop(&self, terminal_id: &str) -> Result<TerminalSession, TerminalError> {
        self.handle(terminal_id)?.stop()
    }

    pub(crate) fn scrollback(&self, terminal_id: &str) -> Option<Vec<u8>> {
        self.lock_inner()
            .terminals
            .get(terminal_id)
            .map(|handle| handle.lock_shared().scrollback.clone())
    }

    pub fn dismiss(&self, terminal_id: &str) -> Result<TerminalSession, TerminalError> {
        let (info, event, bus) = {
            let mut inner = self.lock_inner();
            let Some(handle) = inner.terminals.get(terminal_id).cloned() else {
                return Err(TerminalError::new(
                    "terminal_not_found",
                    "terminal was not found",
                ));
            };
            let info = handle.lock_shared().info.clone();
            if info.running {
                return Err(TerminalError::new(
                    "terminal_running",
                    "terminal is still running",
                ));
            }
            inner.terminals.remove(terminal_id);
            if inner.pin.terminal_id.as_deref() == Some(terminal_id) {
                inner.pin = ActivityPin::default();
            }
            if inner.focus.terminal_id.as_deref() == Some(terminal_id) {
                for existing in inner.terminals.values() {
                    existing.lock_shared().info.active = false;
                }
                inner.focus = ActivityFocusTarget {
                    updated_at: now_millis(),
                    ..ActivityFocusTarget::default()
                };
                inner.active_marble_id = None;
            }
            (info, activity_event(&inner), inner.events.clone())
        };
        bus.publish("", "", "activity.focus", event);
        Ok(info)
    }

    fn handle(&self, terminal_id: &str) -> Result<Arc<TerminalHandle>, TerminalError> {
        self.lock_inner()
            .terminals
            .get(terminal_id)
            .cloned()
            .ok_or_else(|| TerminalError::new("terminal_not_found", "terminal was not found"))
    }

    pub fn activity_live(&self, desktop_available: bool, webrtc: Value) -> Value {
        let inner = self.lock_inner();
        let terminals: Vec<_> = inner
            .terminals
            .values()
            .map(|handle| handle.lock_shared().info.clone())
            .collect();
        json!({
            "activeMarbleId": inner.active_marble_id,
            "focus": inner.focus,
            "pinned": inner.pin,
            "desktop": {
                "available": desktop_available,
                "webrtc": webrtc,
            },
            "terminals": terminals,
        })
    }

    pub fn pin(&self, kind: &str, terminal_id: Option<&str>) -> Result<(), TerminalError> {
        let (event, bus) = {
            let mut inner = self.lock_inner();
            match kind {
                "desktop" => {
                    inner.pin = ActivityPin {
                        kind: "desktop".into(),
                        terminal_id: None,
                        by: "owner".into(),
                    };
                }
                "terminal" => {
                    let Some(id) = terminal_id.filter(|id| !id.is_empty()) else {
                        return Err(TerminalError::new(
                            "invalid_activity_pin",
                            "terminal pin requires terminalId",
                        ));
                    };
                    if !inner.terminals.contains_key(id) {
                        return Err(TerminalError::new(
                            "terminal_not_found",
                            "terminal was not found",
                        ));
                    }
                    inner.pin = ActivityPin {
                        kind: "terminal".into(),
                        terminal_id: Some(id.to_string()),
                        by: "owner".into(),
                    };
                }
                _ => {
                    return Err(TerminalError::new(
                        "invalid_activity_pin",
                        "pin kind must be desktop or terminal",
                    ));
                }
            }
            (activity_event(&inner), inner.events.clone())
        };
        bus.publish("", "", "activity.focus", event);
        Ok(())
    }

    pub fn unpin(&self) {
        let (event, bus) = {
            let mut inner = self.lock_inner();
            inner.pin = ActivityPin::default();
            (activity_event(&inner), inner.events.clone())
        };
        bus.publish("", "", "activity.focus", event);
    }
}

impl TerminalManagerInner {
    fn cli_session_in_use(&self, cli_session_id: &str) -> bool {
        self.terminals.values().any(|handle| {
            let info = handle.lock_shared().info.clone();
            info.running && info.cli_session_id.as_deref() == Some(cli_session_id)
        })
    }

    fn prune_exited(&mut self) {
        let pinned = self.pin.terminal_id.clone();
        let mut exited: Vec<(u64, String)> = self
            .terminals
            .values()
            .filter_map(|handle| {
                let info = handle.lock_shared().info.clone();
                (!info.running && pinned.as_deref() != Some(info.id.as_str()))
                    .then_some((info.created_at, info.id))
            })
            .collect();
        let excess = exited.len().saturating_sub(MAX_EXITED_TERMINALS);
        if excess == 0 {
            return;
        }
        exited.sort();
        for (_, id) in exited.into_iter().take(excess) {
            self.terminals.remove(&id);
        }
    }
}

fn start_terminal_threads(
    handle: Arc<TerminalHandle>,
    mut reader: Box<dyn Read + Send>,
) -> Result<(), TerminalError> {
    let reader_handle = Arc::clone(&handle);
    let id = handle.lock_shared().info.id.clone();
    std::thread::Builder::new()
        .name(format!("marble-terminal-read-{id}"))
        .spawn(move || {
            let mut bytes = [0u8; OUTPUT_READ_BYTES];
            loop {
                match reader.read(&mut bytes) {
                    Ok(0) => break,
                    Ok(read) => reader_handle.record_output(&bytes[..read]),
                    Err(error) if error.kind() == std::io::ErrorKind::Interrupted => continue,
                    Err(_) => break,
                }
            }
            reader_handle.mark_output_eof();
        })
        .map_err(|error| {
            TerminalError::new(
                "terminal_spawn_failed",
                format!("terminal reader thread failed: {error}"),
            )
        })?;
    let watcher_handle = Arc::clone(&handle);
    std::thread::Builder::new()
        .name(format!("marble-terminal-watch-{id}"))
        .spawn(move || {
            loop {
                match watcher_handle.poll_child_exit() {
                    Ok(ChildWait::Exited(code)) => {
                        watcher_handle.mark_exit_after_output(code);
                        return;
                    }
                    Ok(ChildWait::Running) => std::thread::sleep(Duration::from_millis(25)),
                    Err(_) => {
                        watcher_handle.mark_exit_after_output(None);
                        return;
                    }
                }
            }
        })
        .map_err(|error| {
            TerminalError::new(
                "terminal_spawn_failed",
                format!("terminal watcher thread failed: {error}"),
            )
        })?;
    Ok(())
}

const MAX_HERDR_CONTROL_LINE_BYTES: usize = 2 * 1024 * 1024;

fn read_herdr_control_line(
    reader: &mut BufReader<ChildStdout>,
    line: &mut Vec<u8>,
) -> std::io::Result<bool> {
    line.clear();
    loop {
        let available = reader.fill_buf()?;
        if available.is_empty() {
            return Ok(!line.is_empty());
        }
        let newline = available.iter().position(|byte| *byte == b'\n');
        let end = newline.unwrap_or(available.len());
        if line.len().saturating_add(end) > MAX_HERDR_CONTROL_LINE_BYTES {
            let consume = end + usize::from(newline.is_some());
            reader.consume(consume);
            return Err(std::io::Error::new(
                std::io::ErrorKind::InvalidData,
                "Herdr terminal control line is too large",
            ));
        }
        line.extend_from_slice(&available[..end]);
        let consume = end + usize::from(newline.is_some());
        reader.consume(consume);
        if newline.is_some() {
            if line.last() == Some(&b'\r') {
                line.pop();
            }
            return Ok(true);
        }
    }
}

fn start_herdr_terminal_threads(
    handle: Arc<TerminalHandle>,
    stdout: ChildStdout,
) -> Result<(), TerminalError> {
    let reader_handle = Arc::clone(&handle);
    let id = handle.lock_shared().info.id.clone();
    std::thread::Builder::new()
        .name(format!("marble-herdr-read-{id}"))
        .spawn(move || {
            let mut reader = BufReader::with_capacity(64 * 1024, stdout);
            let mut line = Vec::new();
            let mut closed_cleanly = false;
            loop {
                match read_herdr_control_line(&mut reader, &mut line) {
                    Ok(false) => break,
                    Ok(true) => {
                        let Ok(record) = serde_json::from_slice::<Value>(&line) else {
                            break;
                        };
                        match record.get("type").and_then(Value::as_str) {
                            Some("terminal.frame") => {
                                if record.get("encoding").and_then(Value::as_str) != Some("ansi") {
                                    break;
                                }
                                let Some(encoded) = record.get("bytes").and_then(Value::as_str)
                                else {
                                    break;
                                };
                                let Ok(bytes) =
                                    base64::engine::general_purpose::STANDARD.decode(encoded)
                                else {
                                    break;
                                };
                                reader_handle.record_output(&bytes);
                            }
                            Some("terminal.closed") => {
                                closed_cleanly = true;
                                break;
                            }
                            Some(_) => {}
                            None => break,
                        }
                    }
                    Err(error) if error.kind() == std::io::ErrorKind::Interrupted => continue,
                    Err(_) => break,
                }
            }
            reader_handle.mark_output_eof();
            if !closed_cleanly {
                let _ = reader_handle.kill_child();
            }
        })
        .map_err(|error| {
            TerminalError::new(
                "terminal_spawn_failed",
                format!("terminal reader thread failed: {error}"),
            )
        })?;
    let watcher_handle = Arc::clone(&handle);
    std::thread::Builder::new()
        .name(format!("marble-terminal-watch-{id}"))
        .spawn(move || {
            loop {
                match watcher_handle.poll_child_exit() {
                    Ok(ChildWait::Exited(code)) => {
                        watcher_handle.mark_exit_after_output(code);
                        return;
                    }
                    Ok(ChildWait::Running) => std::thread::sleep(Duration::from_millis(25)),
                    Err(_) => {
                        watcher_handle.mark_exit_after_output(None);
                        return;
                    }
                }
            }
        })
        .map_err(|error| {
            TerminalError::new(
                "terminal_spawn_failed",
                format!("terminal watcher thread failed: {error}"),
            )
        })?;
    Ok(())
}

#[derive(Debug)]
pub(crate) struct WebSocketFrame {
    pub fin: bool,
    pub opcode: u8,
    pub payload: Vec<u8>,
}

#[derive(Debug, Default)]
pub(crate) struct WebSocketCodec {
    pending: Vec<u8>,
}

impl WebSocketCodec {
    pub fn push(&mut self, bytes: &[u8]) -> Result<Vec<WebSocketFrame>, &'static str> {
        self.pending.extend_from_slice(bytes);
        let mut frames = Vec::new();
        loop {
            if self.pending.len() < 2 {
                break;
            }
            let first = self.pending[0];
            let second = self.pending[1];
            if first & 0x70 != 0 {
                return Err("websocket extensions are not negotiated");
            }
            let masked = second & 0x80 != 0;
            if !masked {
                return Err("client websocket frames must be masked");
            }
            let opcode = first & 0x0f;
            if !matches!(opcode, 0x0 | 0x1 | 0x2 | 0x8 | 0x9 | 0xa) {
                return Err("unsupported websocket opcode");
            }
            let mut offset = 2;
            let length_kind = second & 0x7f;
            let mut length = u64::from(length_kind);
            if length_kind == 126 {
                if self.pending.len() < offset + 2 {
                    break;
                }
                length = u64::from(u16::from_be_bytes([
                    self.pending[offset],
                    self.pending[offset + 1],
                ]));
                offset += 2;
                if length < 126 {
                    return Err("non-minimal websocket length");
                }
            } else if length_kind == 127 {
                if self.pending.len() < offset + 8 {
                    break;
                }
                length = u64::from_be_bytes([
                    self.pending[offset],
                    self.pending[offset + 1],
                    self.pending[offset + 2],
                    self.pending[offset + 3],
                    self.pending[offset + 4],
                    self.pending[offset + 5],
                    self.pending[offset + 6],
                    self.pending[offset + 7],
                ]);
                offset += 8;
                if length <= u16::MAX as u64 {
                    return Err("non-minimal websocket length");
                }
            }
            if length > MAX_WEBSOCKET_FRAME_BYTES as u64 {
                return Err("websocket frame is too large");
            }
            if matches!(opcode, 0x8..=0xa)
                && (length > 125 || first & 0x80 == 0 || (opcode == 0x8 && length == 1))
            {
                return Err("invalid websocket control frame");
            }
            if self.pending.len() < offset + 4 {
                break;
            }
            let mask_offset = offset;
            offset += 4;
            let length_usize =
                usize::try_from(length).map_err(|_| "websocket frame is too large")?;
            if self.pending.len() < offset + length_usize {
                break;
            }
            let mask = [
                self.pending[mask_offset],
                self.pending[mask_offset + 1],
                self.pending[mask_offset + 2],
                self.pending[mask_offset + 3],
            ];
            let mut payload = self.pending[offset..offset + length_usize].to_vec();
            for (index, byte) in payload.iter_mut().enumerate() {
                *byte ^= mask[index % 4];
            }
            self.pending.drain(..offset + length_usize);
            frames.push(WebSocketFrame {
                fin: first & 0x80 != 0,
                opcode,
                payload,
            });
        }
        Ok(frames)
    }
}

#[derive(Debug, Default)]
pub(crate) struct WebSocketMessageAssembler {
    opcode: Option<u8>,
    payload: Vec<u8>,
}

impl WebSocketMessageAssembler {
    pub fn push(&mut self, frame: WebSocketFrame) -> Result<Option<(u8, Vec<u8>)>, &'static str> {
        match frame.opcode {
            0x0 => {
                if self.opcode.is_none() {
                    return Err("unexpected websocket continuation");
                }
                self.payload.extend_from_slice(&frame.payload);
                if self.payload.len() > MAX_WEBSOCKET_MESSAGE_BYTES {
                    return Err("websocket message is too large");
                }
                if frame.fin {
                    let opcode = self.opcode.take().unwrap_or(1);
                    return Ok(Some((opcode, std::mem::take(&mut self.payload))));
                }
            }
            opcode @ (0x1 | 0x2) => {
                if self.opcode.is_some() {
                    return Err("interleaved websocket message");
                }
                if frame.fin {
                    return Ok(Some((opcode, frame.payload)));
                }
                if frame.payload.len() > MAX_WEBSOCKET_MESSAGE_BYTES {
                    return Err("websocket message is too large");
                }
                self.opcode = Some(opcode);
                self.payload = frame.payload;
            }
            _ => return Err("unexpected websocket data frame"),
        }
        Ok(None)
    }
}

pub(crate) enum TerminalClientMessage {
    Input(Vec<u8>),
    Resize { cols: u16, rows: u16 },
    Ping { at: u64 },
}

pub(crate) fn parse_terminal_client_message(
    payload: &[u8],
) -> Result<TerminalClientMessage, &'static str> {
    let text = std::str::from_utf8(payload).map_err(|_| "terminal message must be UTF-8 JSON")?;
    let value: Value = serde_json::from_str(text).map_err(|_| "terminal message must be JSON")?;
    match value.get("type").and_then(Value::as_str) {
        Some("input") => {
            let encoded = value
                .get("dataBase64")
                .and_then(Value::as_str)
                .ok_or("terminal input is missing dataBase64")?;
            if encoded.len() > (MAX_TERMINAL_INPUT_BYTES / 3 + 1) * 4 {
                return Err("terminal input is too large");
            }
            let bytes = base64::engine::general_purpose::STANDARD
                .decode(encoded)
                .map_err(|_| "terminal input is not valid base64")?;
            if bytes.len() > MAX_TERMINAL_INPUT_BYTES {
                return Err("terminal input is too large");
            }
            Ok(TerminalClientMessage::Input(bytes))
        }
        Some("resize") => {
            let cols = value
                .get("cols")
                .and_then(Value::as_u64)
                .and_then(|value| u16::try_from(value).ok())
                .ok_or("terminal resize has invalid cols")?;
            let rows = value
                .get("rows")
                .and_then(Value::as_u64)
                .and_then(|value| u16::try_from(value).ok())
                .ok_or("terminal resize has invalid rows")?;
            if cols == 0 || rows == 0 || cols > MAX_PTY_DIMENSION || rows > MAX_PTY_DIMENSION {
                return Err("terminal dimensions must be between 1 and 1000");
            }
            Ok(TerminalClientMessage::Resize { cols, rows })
        }
        Some("ping") => Ok(TerminalClientMessage::Ping {
            at: value.get("at").and_then(Value::as_u64).unwrap_or(0),
        }),
        _ => Err("unknown terminal message"),
    }
}

pub(crate) fn websocket_accept_key(key: &str) -> Option<String> {
    let decoded = base64::engine::general_purpose::STANDARD
        .decode(key.trim())
        .ok()?;
    if decoded.len() != 16 {
        return None;
    }
    let mut digest = Sha1::new();
    digest.update(key.trim().as_bytes());
    digest.update(WEBSOCKET_GUID.as_bytes());
    Some(base64::engine::general_purpose::STANDARD.encode(digest.finalize()))
}

pub(crate) fn write_websocket_frame(
    stream: &mut impl Write,
    opcode: u8,
    payload: &[u8],
) -> std::io::Result<()> {
    let mut frame = vec![0x80 | opcode];
    if payload.len() < 126 {
        frame.push(payload.len() as u8);
    } else if payload.len() <= u16::MAX as usize {
        frame.push(126);
        frame.extend_from_slice(&(payload.len() as u16).to_be_bytes());
    } else {
        frame.push(127);
        frame.extend_from_slice(&(payload.len() as u64).to_be_bytes());
    }
    frame.extend_from_slice(payload);
    stream.write_all(&frame)?;
    stream.flush()
}

pub(crate) fn websocket_close_payload(code: u16) -> Vec<u8> {
    code.to_be_bytes().to_vec()
}

pub(crate) fn terminal_ws_write_loop<W: Write>(
    stream: &mut W,
    subscription: TerminalSubscription,
    closed: Arc<AtomicBool>,
) -> std::io::Result<()> {
    if subscription.exited {
        write_terminal_exit(
            stream,
            subscription.exit_code,
            subscription.terminal.updated_at,
        )?;
        closed.store(true, Ordering::SeqCst);
        return Ok(());
    }
    let receiver = subscription.receiver;
    let mut last_ping = std::time::Instant::now();
    loop {
        if closed.load(Ordering::SeqCst) {
            return Ok(());
        }
        match receiver.recv_timeout(Duration::from_secs(1)) {
            Ok(TerminalStreamEvent::Output { seq, bytes }) => {
                if bytes.is_empty() {
                    continue;
                }
                let payload = json!({
                    "type":"output",
                    "seq":seq,
                    "dataBase64":base64::engine::general_purpose::STANDARD.encode(bytes),
                });
                write_websocket_frame(stream, 0x1, payload.to_string().as_bytes())?;
            }
            Ok(TerminalStreamEvent::Exit { code, at }) => {
                write_terminal_exit(stream, code, at)?;
                closed.store(true, Ordering::SeqCst);
                return Ok(());
            }
            Ok(TerminalStreamEvent::Heartbeat) => {}
            Err(mpsc::RecvTimeoutError::Timeout) => {
                if last_ping.elapsed() >= Duration::from_secs(25) {
                    write_websocket_frame(stream, 0x9, &[])?;
                    last_ping = std::time::Instant::now();
                }
            }
            Err(mpsc::RecvTimeoutError::Disconnected) => {
                let _ = write_websocket_frame(stream, 0x8, &websocket_close_payload(1000));
                closed.store(true, Ordering::SeqCst);
                return Ok(());
            }
        }
    }
}

fn write_terminal_exit<W: Write>(
    stream: &mut W,
    code: Option<u32>,
    at: u64,
) -> std::io::Result<()> {
    let payload = json!({"type":"exit","code":code,"at":at});
    write_websocket_frame(stream, 0x1, payload.to_string().as_bytes())?;
    write_websocket_frame(stream, 0x8, &websocket_close_payload(1000))
}

pub(crate) fn terminal_ws_read_loop<S>(
    mut stream: S,
    manager: TerminalManager,
    terminal_id: String,
    closed: Arc<AtomicBool>,
) where
    S: Read + Write,
{
    let mut codec = WebSocketCodec::default();
    let mut assembler = WebSocketMessageAssembler::default();
    let mut bytes = [0u8; 8192];
    loop {
        if closed.load(Ordering::SeqCst) {
            return;
        }
        match stream.read(&mut bytes) {
            Ok(0) => {
                closed.store(true, Ordering::SeqCst);
                return;
            }
            Ok(read) => {
                let frames = match codec.push(&bytes[..read]) {
                    Ok(frames) => frames,
                    Err(message) => {
                        terminal_ws_protocol_error(&mut stream, message);
                        closed.store(true, Ordering::SeqCst);
                        return;
                    }
                };
                for frame in frames {
                    match frame.opcode {
                        0x8 => {
                            let _ = write_websocket_frame(
                                &mut stream,
                                0x8,
                                &websocket_close_payload(1000),
                            );
                            closed.store(true, Ordering::SeqCst);
                            return;
                        }
                        0x9 => {
                            if write_websocket_frame(&mut stream, 0xa, &frame.payload).is_err() {
                                closed.store(true, Ordering::SeqCst);
                                return;
                            }
                        }
                        0xa => {}
                        0x0..=0x2 => {
                            let message = match assembler.push(frame) {
                                Ok(message) => message,
                                Err(message) => {
                                    terminal_ws_protocol_error(&mut stream, message);
                                    closed.store(true, Ordering::SeqCst);
                                    return;
                                }
                            };
                            if let Some((_opcode, payload)) = message
                                && let Err(message) = terminal_ws_application_message(
                                    &mut stream,
                                    &manager,
                                    &terminal_id,
                                    &payload,
                                )
                            {
                                terminal_ws_protocol_error(&mut stream, message);
                                closed.store(true, Ordering::SeqCst);
                                return;
                            }
                        }
                        _ => {
                            terminal_ws_protocol_error(&mut stream, "unsupported websocket opcode");
                            closed.store(true, Ordering::SeqCst);
                            return;
                        }
                    }
                }
            }
            Err(error)
                if matches!(
                    error.kind(),
                    std::io::ErrorKind::WouldBlock
                        | std::io::ErrorKind::TimedOut
                        | std::io::ErrorKind::Interrupted
                ) =>
            {
                // The socket timeout is what lets the output writer share the
                // TLS/plain stream mutex. Yield after releasing it so an idle
                // client cannot monopolize the lock and starve live PTY output.
                std::thread::sleep(Duration::from_millis(2));
            }
            Err(_) => {
                closed.store(true, Ordering::SeqCst);
                return;
            }
        }
    }
}

fn terminal_ws_application_message<W: Write>(
    stream: &mut W,
    manager: &TerminalManager,
    terminal_id: &str,
    payload: &[u8],
) -> Result<(), &'static str> {
    match parse_terminal_client_message(payload)? {
        TerminalClientMessage::Input(bytes) => {
            if let Err(error) = manager.write_input(terminal_id, &bytes) {
                let _ = write_terminal_ws_error(stream, error.message());
            }
        }
        TerminalClientMessage::Resize { cols, rows } => {
            if let Err(error) = manager.resize(terminal_id, cols, rows) {
                let _ = write_terminal_ws_error(stream, error.message());
            }
        }
        TerminalClientMessage::Ping { at } => {
            let payload = json!({"type":"pong","at":at});
            let _ = write_websocket_frame(stream, 0x1, payload.to_string().as_bytes());
        }
    }
    Ok(())
}

fn write_terminal_ws_error<W: Write>(stream: &mut W, message: &str) -> std::io::Result<()> {
    let payload = json!({"type":"error","message":message});
    write_websocket_frame(stream, 0x1, payload.to_string().as_bytes())
}

fn terminal_ws_protocol_error<W: Write>(stream: &mut W, message: &'static str) {
    let _ = write_terminal_ws_error(stream, message);
    let _ = write_websocket_frame(stream, 0x8, &websocket_close_payload(1003));
}
