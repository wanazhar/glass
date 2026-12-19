//! A Connect-owned graphical session shared by the browser and GC tools.
//!
//! The session is deliberately isolated from the host login desktop. It is
//! started only by an explicit Connect request and remains alive when a viewer
//! disconnects.

use base64::Engine;
use serde_json::{Value, json};
use std::{
    collections::{HashMap, HashSet},
    fs::File,
    io::{BufRead, BufReader, Read, Write},
    os::unix::{
        fs::{FileTypeExt, OpenOptionsExt, PermissionsExt},
        net::{UnixListener, UnixStream},
    },
    path::{Path, PathBuf},
    process::Child,
    sync::{Arc, Mutex},
    thread,
    time::{Duration, Instant},
};

mod accessibility;
mod apps;
mod capture;
mod clipboard;
mod files;
mod input;
mod input_focus;
mod process;
mod recording;
mod supervisor;
mod updates;
mod video;
mod windows;
// Damage-driven in-process capture is implemented over XCB, XDamage, and
// SysV shared memory — all Linux infrastructure in the managed-desktop
// deployment. Other targets compile the ffmpeg x11grab fallback only.
#[cfg(target_os = "linux")]
mod xcb_capture;
use capture::Frames;

const WIDTH: u32 = 1280;
const HEIGHT: u32 = 800;
const MAX_FRAME: usize = 4 * 1024 * 1024;
const FRAME_STALE_AFTER: Duration = Duration::from_millis(1800);
const LEASE_SOCKET: &str = "desktop-agent.sock";
const MAX_CACHED_ACCESSIBILITY_WINDOWS: usize = 64;
const AGENT_MESSAGE_MAX: u64 = 6 * 1024 * 1024;
const DEFAULT_PROFILE_ID: &str = "default";
type VerifiedDesktopFrame = (String, PathBuf, u64, u64, Arc<capture::Frame>);

fn app_tokens(value: &str) -> std::collections::BTreeSet<String> {
    value
        .trim()
        .trim_end_matches(".desktop")
        .split(|character: char| !character.is_ascii_alphanumeric())
        .filter(|part| !part.is_empty())
        .map(|part| part.to_ascii_lowercase())
        .filter(|part| {
            !matches!(
                part.as_str(),
                "com"
                    | "org"
                    | "net"
                    | "io"
                    | "dev"
                    | "app"
                    | "apps"
                    | "desktop"
                    | "www"
                    | "server"
                    | "service"
                    | "daemon"
                    | "bin"
            )
        })
        .collect()
}

fn compact_app(value: &str) -> String {
    value
        .chars()
        .filter(|character| character.is_ascii_alphanumeric())
        .flat_map(char::to_lowercase)
        .collect()
}

/// Whether a desktop-entry id, window class or focused-app label plausibly
/// names the same application. Snap ids use `snap_app`, reverse-DNS classes
/// carry vendor parts, and window managers often use only the binary name.
pub(super) fn same_desktop_app(left: &str, right: &str) -> bool {
    let left = left.trim().trim_end_matches(".desktop");
    let right = right.trim().trim_end_matches(".desktop");
    if left.eq_ignore_ascii_case(right) {
        return true;
    }
    let left_compact = compact_app(left);
    let right_compact = compact_app(right);
    if !left_compact.is_empty() && left_compact == right_compact {
        return true;
    }
    let left_tokens = app_tokens(left);
    let right_tokens = app_tokens(right);
    if left_tokens.is_empty() || right_tokens.is_empty() {
        return false;
    }
    // Snap aliases often carry only the application token while WM_CLASS adds
    // vendor parts. A subset relation joins those spellings but does not make
    // unrelated vendors' generic terminal/files applications interchangeable.
    let (smaller, larger) = if left_tokens.len() <= right_tokens.len() {
        (&left_tokens, &right_tokens)
    } else {
        (&right_tokens, &left_tokens)
    };
    if smaller.len() == 1
        && larger.len() > 1
        && smaller.iter().any(|token| {
            matches!(
                token.as_str(),
                "terminal"
                    | "files"
                    | "filemanager"
                    | "browser"
                    | "editor"
                    | "texteditor"
                    | "calculator"
                    | "settings"
                    | "mail"
                    | "calendar"
                    | "photos"
                    | "music"
                    | "video"
                    | "viewer"
            )
        })
    {
        return false;
    }
    smaller.is_subset(larger)
}

/// One streamed frame with its timing: capture sequence and clock, JPEG bytes, encode time, and age at send.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TimedFrame {
    pub seq: u64,
    pub time_ms: u64,
    pub jpeg: Vec<u8>,
    pub encode_ms: u64,
    pub age_ms: u64,
    /// Changes only when the picture does; equal values mean an identical frame.
    pub content: u64,
}

impl From<(u64, u64, Vec<u8>)> for TimedFrame {
    fn from((seq, time_ms, jpeg): (u64, u64, Vec<u8>)) -> Self {
        Self {
            seq,
            time_ms,
            jpeg,
            encode_ms: 0,
            age_ms: 0,
            content: seq,
        }
    }
}
const STALE_WINDOW_SELECTOR_RECOVERY: &str = "windowId is stale or no longer visible; call desktop_observe without windowId, then use a fresh visible windowId from its windows list";
static STOPPING: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// Typed action kinds for the managed desktop action contract. Callers resolve
/// a fresh observation target and send one typed action; dispatch is bounded and
/// rejects ad-hoc action names before input reaches the desktop.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DesktopAction {
    Click,
    Focus,
    SetText,
}

impl DesktopAction {
    /// Parse one typed desktop action name.
    pub fn parse(name: &str) -> Result<Self, String> {
        match name {
            "click" => Ok(Self::Click),
            "focus" => Ok(Self::Focus),
            "set_text" => Ok(Self::SetText),
            other => Err(format!(
                "action must be click, focus, or set_text; got {other:?}.{}",
                crate::tools::did_you_mean(other, &["click", "focus", "set_text"])
            )),
        }
    }

    /// Stable typed action name used for dispatch and post-action evidence.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Click => "click",
            Self::Focus => "focus",
            Self::SetText => "set_text",
        }
    }
}

/// Bounded post-action wait. Polls the action postcondition until it holds or
/// the deadline expires, then reports the last bounded state.
pub fn post_action_wait_until<F>(mut predicate: F, deadline: Duration) -> (bool, String)
where
    F: FnMut() -> bool,
{
    let started = Instant::now();
    let expires_at = started + deadline;
    let mut state = String::from("pending");
    let satisfied = loop {
        if predicate() {
            state = String::from("satisfied");
            break true;
        }
        if Instant::now() >= expires_at {
            break false;
        }
        thread::sleep(Duration::from_millis(150));
    };
    (satisfied, state)
}

#[cfg(test)]
mod launch_outcome_tests {
    #[test]
    fn the_status_response_carries_the_launch_failure_for_the_same_session() {
        let status = serde_json::json!({
            "sessionId": "session-a",
            "lastLaunchError": "launcher exited 1: boom"
        });
        let failure = super::launch_error_from_status(&status, "session-a");
        assert!(
            failure.as_deref().is_some_and(|f| f.contains("boom")),
            "{failure:?}"
        );
    }

    #[test]
    fn the_launch_failure_is_scoped_to_the_recording_session() {
        let status = serde_json::json!({
            "sessionId": "session-a",
            "lastLaunchError": "launcher exited 1: boom"
        });
        assert_eq!(
            super::launch_error_from_status(&status, "session-other"),
            None,
            "a different session must not inherit the failure"
        );
    }

    #[test]
    fn a_successful_launch_leaves_nothing_to_report() {
        let status = serde_json::json!({
            "sessionId": "session-a",
            "lastLaunchError": null
        });
        assert_eq!(super::launch_error_from_status(&status, "session-a"), None);
    }
}

#[cfg(test)]
fn is_browser_application(name: &str) -> bool {
    name.to_ascii_lowercase().contains("chrom")
}

fn random_accessibility_revision() -> Result<u64, String> {
    let mut bytes = [0u8; 8];
    ring::rand::SecureRandom::fill(&ring::rand::SystemRandom::new(), &mut bytes)
        .map_err(|_| "Secure random unavailable")?;
    Ok((u64::from_be_bytes(bytes) & ((1u64 << 62) - 1)) | (1u64 << 62))
}

pub fn arm_shutdown() {
    unsafe extern "C" fn signal_shutdown(_: std::ffi::c_int) {
        STOPPING.store(true, std::sync::atomic::Ordering::Release);
    }
    unsafe {
        libc::signal(
            libc::SIGTERM,
            signal_shutdown as *const () as libc::sighandler_t,
        );
        libc::signal(
            libc::SIGINT,
            signal_shutdown as *const () as libc::sighandler_t,
        );
    }
}

pub fn stopping() -> bool {
    STOPPING.load(std::sync::atomic::Ordering::Acquire)
}

pub(crate) fn run_supervisor(
    profile: &Path,
    workspace: &Path,
    environment: &str,
) -> Result<(), String> {
    let environment =
        process::Environment::parse(environment).ok_or("environment must be gnome or xfce")?;
    supervisor::run(profile, workspace, environment)
}

pub fn service_running() -> bool {
    UnixStream::connect(crate::config::data_dir().join(LEASE_SOCKET)).is_ok()
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Lease {
    Agent,
    Human,
    ReadOnly,
}

impl Lease {
    fn as_str(self) -> &'static str {
        match self {
            Self::Agent => "agent",
            Self::Human => "human",
            Self::ReadOnly => "read-only",
        }
    }
}

#[derive(Clone)]
struct CaptureSession {
    id: String,
    workspace: PathBuf,
    frames: Arc<Mutex<Frames>>,
}

impl CaptureSession {
    fn new(session: &ManagedSession) -> Self {
        Self {
            id: session.id.clone(),
            workspace: session.workspace.clone(),
            frames: session.frames.clone(),
        }
    }
}

struct ManagedSession {
    id: String,
    display: String,
    environment: process::Environment,
    lifecycle: process::Lifecycle,
    profile_id: Option<String>,
    workspace: PathBuf,
    owner: SessionOwner,
    auth_cookie: [u8; 16],
    directory: PathBuf,
    xvfb: Option<Child>,
    desktop: Option<Child>,
    capture: Option<capture::Capture>,
    capture_started_at: Option<Instant>,
    capture_retry_at: Option<Instant>,
    frames: Arc<Mutex<Frames>>,
    session_bus_address: String,
    /// A process-wide lock keeps one Connect gateway authoritative for the
    /// active desktop and its cached lease/input state.
    _profile_lock: Option<File>,
    accessibility_revision: u64,
    accessibility_registry_ready: bool,
    accessibility_targets: HashMap<String, accessibility::Target>,
    accessibility_windows: HashMap<String, accessibility::WindowRoot>,
    lease: Lease,
    held_buttons: HashSet<u8>,
    held_keys: HashSet<String>,
    scroll_x_remainder: f64,
    scroll_y_remainder: f64,
    /// Error of the most recent launch attempt in this session, cleared by
    /// the next successful launch. Lives in the session itself, so every
    /// client of the agent socket — not only the process that happened to
    /// launch — can see why there is nothing to wait for, for as long as
    /// the session lives.
    last_launch_error: Option<String>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum SessionOwner {
    Gateway,
    Supervisor,
    Attached,
}

impl Drop for ManagedSession {
    fn drop(&mut self) {
        if let Some(capture) = self.capture.as_mut() {
            capture.terminate();
        }
        if self.owner != SessionOwner::Attached {
            if let Some(desktop) = self.desktop.as_mut() {
                capture::stop_child(desktop);
            }
            if let Some(xvfb) = self.xvfb.as_mut() {
                capture::stop_child(xvfb);
            }
            let _ = std::fs::remove_dir_all(&self.directory);
        }
    }
}

/// Owns at most one isolated desktop session and serializes lease changes with
/// every input event. Connect and the local GC tool bridge share this object.
pub struct Desktop {
    workspace: PathBuf,
    root: PathBuf,
    /// Serializes user-visible acts, lease changes, and session lifecycle.
    /// Accessibility observation does not hold this lock.
    control: Mutex<()>,
    /// Ensures concurrent first app launches share one registry warm-up.
    accessibility_registry_init: Mutex<()>,
    session: Mutex<Option<ManagedSession>>,
    /// Capture lookup used by realtime video. Keeping it separate from the
    /// mutable input session means a drag or key injection cannot freeze the
    /// video path for the duration of that input.
    capture_session: Mutex<Option<CaptureSession>>,
    region_checkpoints: Mutex<updates::Checkpoints>,
    video_encoder: Mutex<Option<(String, video::H264Encoder)>>,
    input_focus: Arc<Mutex<input_focus::InputFocusState>>,
    input_focus_watcher: Arc<Mutex<input_focus::InputFocusWatcherState>>,
}

/// Preflight findings a human or model can act on before desktop work fails
/// mid-task: snap confinement against the cookie path, missing X11 tools,
/// GLX/DRI3 rendering, browser availability and portal reachability.
pub(crate) fn desktop_doctor_warnings() -> Vec<String> {
    let mut warnings = Vec::new();
    let present = |name: &str| {
        std::env::var_os("PATH")
            .map(|paths| {
                std::env::split_paths(&paths).any(|directory| directory.join(name).is_file())
            })
            .unwrap_or(false)
    };
    for (tool, why) in [
        ("wmctrl", "window operations will use the slower xprop path"),
        ("xdotool", "some window focus fallbacks are unavailable"),
        (
            "xprop",
            "window listing and launch verification cannot work",
        ),
        ("xwininfo", "window geometry cannot be read"),
    ] {
        if !present(tool) {
            warnings.push(format!("{tool} is not installed: {why}"));
        }
    }
    let snap_browsers: Vec<&str> = ["/snap/bin/chromium", "/snap/bin/firefox"]
        .into_iter()
        .filter(|path| Path::new(path).exists())
        .collect();
    let deb_browser = ["google-chrome", "chromium-browser", "firefox"]
        .iter()
        .any(|name| present(name) && !name.starts_with("/snap"));
    if !snap_browsers.is_empty() && !deb_browser {
        warnings.push(
            "the only browsers are strict snaps; launches need the shared non-hidden Xauthority cookie or AppArmor denies X authentication"
                .to_owned(),
        );
    }
    if !snap_browsers.is_empty() {
        let runtime = std::env::var_os("XDG_RUNTIME_DIR")
            .map(PathBuf::from)
            .filter(|path| path.join("bus").exists())
            .or_else(|| {
                let euid = unsafe { libc::geteuid() };
                let runtime = PathBuf::from(format!("/run/user/{euid}"));
                runtime.join("bus").exists().then_some(runtime)
            });
        if runtime.is_none() {
            warnings.push(
                "no real user systemd runtime (XDG_RUNTIME_DIR/bus): snap launches cannot be wrapped in a systemd scope and fall back to plain execution; enable lingering (`loginctl enable-linger`) or log in"
                    .to_owned(),
            );
        }
    }
    warnings.extend(render_and_portal_probes(present));
    warnings
}

/// Real capability probes rather than presence checks: GLX/DRI3 rendering
/// on the host display through glxinfo's own verdict, and portal
/// reachability on the real user bus.
fn render_and_portal_probes(present: impl Fn(&str) -> bool) -> Vec<String> {
    let mut warnings = Vec::new();
    if !present("glxinfo") {
        warnings.push(
            "glxinfo is not installed: GLX/DRI3 rendering capability cannot be diagnosed"
                .to_owned(),
        );
    } else if let Some(display) = std::env::var_os("DISPLAY") {
        let probe = std::process::Command::new("glxinfo")
            .args(["-B"])
            .env("DISPLAY", &display)
            .stdin(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .output();
        match probe {
            Ok(output) if output.status.success() => {
                let text = String::from_utf8_lossy(&output.stdout);
                let renderer = text
                    .lines()
                    .find_map(|line| line.strip_prefix("OpenGL renderer string:").map(str::trim))
                    .unwrap_or_default();
                if renderer.to_ascii_lowercase().contains("llvmpipe")
                    || renderer.to_ascii_lowercase().contains("softpipe")
                    || renderer.is_empty()
                {
                    warnings.push(format!(
                        "GLX on the host display renders in software ({renderer}); GL-heavy applications such as snap terminals start slowly and draw slowly"
                    ));
                }
            }
            _ => warnings.push(
                "glxinfo could not query the host display: GLX/DRI3 rendering capability is unknown; GL applications may not start"
                    .to_owned(),
            ),
        }
    }
    // Portal reachability: activating org.freedesktop.portal.Desktop on the
    // real user bus must answer quickly. When it cannot, GTK4 applications
    // stall for minutes at display-open probing the portal registry — the
    // exact failure launches avoid by keeping applications off the host
    // bus, so the warning explains what the person will see elsewhere.
    let runtime = std::env::var_os("XDG_RUNTIME_DIR")
        .map(PathBuf::from)
        .filter(|path| path.join("bus").exists())
        .or_else(|| {
            let euid = unsafe { libc::geteuid() };
            let runtime = PathBuf::from(format!("/run/user/{euid}"));
            runtime.join("bus").exists().then_some(runtime)
        });
    if let Some(runtime) = runtime {
        // A real activation probe, not a name listing: activatable-but-broken
        // portals are exactly the dangerous case, and a list cannot tell
        // them apart from healthy ones. The probe result is cached, so the
        // one bounded timeout it can cost is paid once per process.
        if !apps::user_bus_portal_healthy(&runtime.display().to_string()) {
            warnings.push(
                "xdg-desktop-portal does not answer activation on the user bus: applications that talk to the host bus (file dialogs, screen sharing) will stall or fail; snap launches therefore run without the host bus on this host".to_owned(),
            );
        }
    }
    warnings
}

fn cached_desktop_doctor_warnings() -> Vec<String> {
    static WARNINGS: std::sync::OnceLock<Vec<String>> = std::sync::OnceLock::new();
    WARNINGS.get_or_init(desktop_doctor_warnings).clone()
}

impl Desktop {
    pub fn new(workspace: PathBuf) -> Self {
        Self {
            workspace,
            root: crate::config::data_dir().join("desktop"),
            control: Mutex::new(()),
            accessibility_registry_init: Mutex::new(()),
            session: Mutex::new(None),
            capture_session: Mutex::new(None),
            region_checkpoints: Mutex::new(updates::Checkpoints::default()),
            video_encoder: Mutex::new(None),
            input_focus: input_focus::shared_focus(),
            input_focus_watcher: input_focus::shared_watcher(),
        }
    }

    pub fn status(&self) -> Value {
        let capabilities = self.capabilities();
        let control = match self.control.try_lock() {
            Ok(control) => control,
            Err(std::sync::TryLockError::WouldBlock) => {
                return self.busy_status(capabilities);
            }
            Err(std::sync::TryLockError::Poisoned(error)) => error.into_inner(),
        };
        let restore_error = self.restore_reusable_session_locked().err();
        drop(control);
        let session = self.session.lock().unwrap();
        let Some(session) = session.as_ref() else {
            return json!({
                "available": false,
                "captureAvailable": false,
                "sessionAvailable": false,
                "starting": false,
                "lastLaunchError": null,
                "sessionId": null,
                "mode": null,
                "environment": null,
                "lifecycle": null,
                "profileId": null,
                "displayId": null,
                "workspaceRoot": self.workspace,
                "lease": "agent",
                "width": null,
                "height": null,
                "frameSeq": null,
                "frameAgeMs": null,
                "frameTimeMs": null,
                "error": restore_error,
                "captureError": null,
                "regionUpdates": 1,
                "displayServer": "x11",
                "hostSession": host_session(),
                "capabilities": capabilities,
                "warnings": cached_desktop_doctor_warnings()
            });
        };
        let frames = session.frames.lock().unwrap();
        let age = frames
            .current
            .as_ref()
            .map(|frame| frame.captured_at.elapsed());
        let fresh = age.is_some_and(|age| age <= FRAME_STALE_AFTER);
        let capture_error = if fresh {
            None
        } else {
            frames
                .error
                .clone()
                .or_else(|| Some("Desktop frame source is stale".into()))
        };
        json!({
            "available": true,
            "captureAvailable": fresh,
            "sessionAvailable": true,
            "starting": false,
            "lastLaunchError": session.last_launch_error.clone(),
            "sessionId": session.id,
            "mode": "managedVirtualSession",
            "environment": session.environment.as_str(),
            "lifecycle": session.lifecycle.as_str(),
            "profileId": session.profile_id,
            "displayId": session.display,
            "xauthorityPath": session.directory.join("Xauthority"),
            "workspaceRoot": session.workspace,
            "lease": session.lease.as_str(),
            "width": WIDTH,
            "height": HEIGHT,
            "frameSeq": frames.current.as_ref().map(|frame| frame.seq),
            "frameAgeMs": age.map(|age| age.as_millis()),
            "frameTimeMs": frames.current.as_ref().map(|frame| frame.since_start_ms),
            "error": restore_error,
            "captureError": capture_error,
            "regionUpdates": 1,
            "displayServer": "x11",
            "hostSession": host_session(),
            "capabilities": capabilities,
            "warnings": cached_desktop_doctor_warnings()
        })
    }

    fn busy_status(&self, capabilities: Value) -> Value {
        let mut value = json!({
            "available": false,
            "captureAvailable": false,
            "sessionAvailable": false,
            "starting": true,
            "lastLaunchError": null,
            "sessionId": null,
            "mode": null,
            "environment": null,
            "lifecycle": null,
            "profileId": null,
            "displayId": null,
            "workspaceRoot": self.workspace,
            "lease": "agent",
            "width": null,
            "height": null,
            "frameSeq": null,
            "frameAgeMs": null,
            "frameTimeMs": null,
            "error": "The managed desktop is starting or changing state",
            "captureError": null,
            "regionUpdates": 1,
            "displayServer": "x11",
            "hostSession": host_session(),
            "capabilities": capabilities,
            "warnings": cached_desktop_doctor_warnings()
        });
        if let Ok(session) = self.session.try_lock()
            && let Some(session) = session.as_ref()
            && let Some(object) = value.as_object_mut()
        {
            object.insert("available".into(), json!(true));
            object.insert("sessionAvailable".into(), json!(true));
            object.insert("sessionId".into(), json!(session.id));
            object.insert("mode".into(), json!("managedVirtualSession"));
            object.insert("environment".into(), json!(session.environment.as_str()));
            object.insert("lifecycle".into(), json!(session.lifecycle.as_str()));
            object.insert("profileId".into(), json!(session.profile_id));
            object.insert("displayId".into(), json!(session.display));
            object.insert(
                "xauthorityPath".into(),
                json!(session.directory.join("Xauthority")),
            );
            object.insert("workspaceRoot".into(), json!(session.workspace));
            object.insert("lease".into(), json!(session.lease.as_str()));
            object.insert("width".into(), json!(WIDTH));
            object.insert("height".into(), json!(HEIGHT));
            object.insert("error".into(), Value::Null);
        }
        value
    }

    fn capabilities(&self) -> Value {
        let xfce_reason = process::environment_dependency_error(process::Environment::Xfce);
        let gnome_reason = process::environment_dependency_error(process::Environment::Gnome);
        json!([
            {
                "environment":"gnome",
                "lifecycle":"reusable",
                "label":"Reusable GNOME workspace",
                "available":gnome_reason.is_none(),
                "reason":gnome_reason,
                "profileId":DEFAULT_PROFILE_ID,
                "profileExists":self.profile_dir().is_dir()
            },
            {
                "environment":"xfce",
                "lifecycle":"disposable",
                "label":"Quick XFCE desktop",
                "available":xfce_reason.is_none(),
                "reason":xfce_reason,
                "profileId":null,
                "profileExists":false
            }
        ])
    }

    fn profile_dir(&self) -> PathBuf {
        self.root.join("profiles").join(DEFAULT_PROFILE_ID)
    }

    fn lock_managed_profile(&self) -> Result<File, String> {
        match std::fs::symlink_metadata(&self.root) {
            Ok(metadata) if metadata.file_type().is_symlink() || !metadata.is_dir() => {
                return Err("Desktop storage path must be a real directory".into());
            }
            Ok(_) => {}
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                std::fs::create_dir_all(&self.root)
                    .map_err(|error| format!("Desktop storage: {error}"))?;
            }
            Err(error) => return Err(format!("Checking desktop storage: {error}")),
        }
        let metadata = std::fs::symlink_metadata(&self.root)
            .map_err(|error| format!("Checking desktop storage: {error}"))?;
        if metadata.file_type().is_symlink() || !metadata.is_dir() {
            return Err("Desktop storage path must be a real directory".into());
        }
        std::fs::set_permissions(&self.root, std::fs::Permissions::from_mode(0o700))
            .map_err(|error| format!("Desktop storage permissions: {error}"))?;
        let directory = self.root.join("profile-locks");
        match std::fs::symlink_metadata(&directory) {
            Ok(metadata) if metadata.file_type().is_symlink() || !metadata.is_dir() => {
                return Err("Desktop profile lock path must be a private directory".into());
            }
            Ok(_) => {}
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                std::fs::create_dir(&directory)
                    .map_err(|error| format!("Desktop profile locks: {error}"))?;
            }
            Err(error) => return Err(format!("Checking desktop profile locks: {error}")),
        }
        std::fs::set_permissions(&directory, std::fs::Permissions::from_mode(0o700))
            .map_err(|error| format!("Desktop profile lock permissions: {error}"))?;
        let lock_path = directory.join(format!("{DEFAULT_PROFILE_ID}.lock"));
        let mut options = std::fs::OpenOptions::new();
        options
            .read(true)
            .write(true)
            .create(true)
            .mode(0o600)
            .custom_flags(libc::O_NOFOLLOW | libc::O_CLOEXEC);
        let lock = options
            .open(&lock_path)
            .map_err(|error| format!("Opening desktop profile lock: {error}"))?;
        lock.set_permissions(std::fs::Permissions::from_mode(0o600))
            .map_err(|error| format!("Setting desktop profile lock permissions: {error}"))?;
        fs2::FileExt::try_lock_exclusive(&lock)
            .map_err(|_| "Another Connect gateway owns the managed desktop".to_owned())?;
        Ok(lock)
    }

    pub fn start(&self) -> Result<Value, String> {
        self.start_environment(process::Environment::Xfce, process::Lifecycle::Disposable)
    }

    pub fn start_selected(&self, environment: &str, lifecycle: &str) -> Result<Value, String> {
        let environment =
            process::Environment::parse(environment).ok_or("environment must be gnome or xfce")?;
        let lifecycle = process::Lifecycle::parse(lifecycle)
            .ok_or("lifecycle must be reusable or disposable")?;
        self.start_environment(environment, lifecycle)
    }

    fn start_environment(
        &self,
        environment: process::Environment,
        lifecycle: process::Lifecycle,
    ) -> Result<Value, String> {
        if stopping() {
            return Err("Connect desktop service is stopping".into());
        }
        let _control = self
            .control
            .lock()
            .map_err(|_| "Desktop control unavailable")?;
        let mut guard = self
            .session
            .lock()
            .map_err(|_| "Desktop state unavailable")?;
        if guard.is_some() {
            return Err("A managed desktop session is already running".into());
        }
        let profile_lock = self.lock_managed_profile()?;
        let session = self.start_session(environment, lifecycle, profile_lock)?;
        let id = session.id.clone();
        let display = session.display.clone();
        let profile_id = session.profile_id.clone();
        let capture_session = CaptureSession::new(&session);
        *guard = Some(session);
        *self
            .capture_session
            .lock()
            .map_err(|_| "Desktop capture state unavailable")? = Some(capture_session);
        Ok(
            json!({"started":true,"sessionId":id,"mode":"managedVirtualSession","environment":environment.as_str(),"lifecycle":lifecycle.as_str(),"profileId":profile_id,"displayId":display,"width":WIDTH,"height":HEIGHT}),
        )
    }

    fn start_session(
        &self,
        environment: process::Environment,
        lifecycle: process::Lifecycle,
        profile_lock: File,
    ) -> Result<ManagedSession, String> {
        if let Some(reason) = process::environment_dependency_error(environment) {
            return Err(reason);
        }
        if lifecycle == process::Lifecycle::Disposable
            && supervisor::status(&self.profile_dir())?.is_some()
        {
            return Err("Stop the reusable desktop before starting a quick desktop".into());
        }
        match lifecycle {
            process::Lifecycle::Disposable => {
                let mut session = process::start_session_with_environment(
                    &self.workspace,
                    &self.root,
                    environment,
                    lifecycle,
                    None,
                )?;
                session._profile_lock = Some(profile_lock);
                Ok(session)
            }
            process::Lifecycle::Reusable => {
                let profile = self.profile_dir();
                let workspace = if environment == process::Environment::Gnome {
                    self.workspace.clone()
                } else {
                    profile.join("workspace")
                };
                let descriptor = supervisor::start_or_attach(&profile, &workspace, environment)?;
                self.attach_reusable_session(&descriptor, profile_lock)
            }
        }
    }

    fn restore_reusable_session(&self) -> Result<(), String> {
        let _control = self
            .control
            .lock()
            .map_err(|_| "Desktop control unavailable")?;
        self.restore_reusable_session_locked()
    }

    fn restore_reusable_session_locked(&self) -> Result<(), String> {
        {
            let guard = self
                .session
                .lock()
                .map_err(|_| "Desktop state unavailable")?;
            if guard.is_some() {
                return Ok(());
            }
        }
        let profile = self.profile_dir();
        let profile_lock = self.lock_managed_profile()?;
        let descriptor = match supervisor::status(&profile) {
            Ok(descriptor) => descriptor,
            Err(error) => {
                let reset = supervisor::reset_stale(&profile);
                return Err(match reset {
                    Ok(()) => format!(
                        "The previous reusable desktop supervisor was incompatible and is being replaced: {error}"
                    ),
                    Err(reset) => format!(
                        "The previous reusable desktop supervisor is incompatible and could not be replaced: {error}; {reset}"
                    ),
                });
            }
        };
        if let Some(descriptor) = descriptor {
            match self.attach_reusable_session(&descriptor, profile_lock) {
                Ok(session) => {
                    let mut guard = self
                        .session
                        .lock()
                        .map_err(|_| "Desktop state unavailable")?;
                    if guard.is_none() {
                        let capture_session = CaptureSession::new(&session);
                        *guard = Some(session);
                        *self
                            .capture_session
                            .lock()
                            .unwrap_or_else(|error| error.into_inner()) = Some(capture_session);
                    }
                }
                Err(error) => {
                    let reset = supervisor::reset_stale(&profile);
                    return Err(match reset {
                        Ok(()) => format!(
                            "The previous reusable desktop session was stale and is being replaced: {error}"
                        ),
                        Err(reset) => format!(
                            "The previous reusable desktop session is stale and could not be replaced: {error}; {reset}"
                        ),
                    });
                }
            }
        }
        Ok(())
    }

    #[cfg(target_os = "linux")]
    fn terminate_orphaned_capture(display: &str) {
        let target = format!("{display}.0");
        let mut matched = Vec::new();
        if let Ok(entries) = std::fs::read_dir("/proc") {
            for entry in entries.flatten() {
                let Some(pid) = entry
                    .file_name()
                    .to_str()
                    .and_then(|name| name.parse::<u32>().ok())
                else {
                    continue;
                };
                if pid == std::process::id() {
                    continue;
                }
                let Ok(cmdline) = std::fs::read(entry.path().join("cmdline")) else {
                    continue;
                };
                let arguments: Vec<&str> = cmdline
                    .split(|byte| *byte == 0)
                    .filter_map(|part| std::str::from_utf8(part).ok())
                    .filter(|part| !part.is_empty())
                    .collect();
                let is_capture = arguments
                    .first()
                    .is_some_and(|program| program.ends_with("ffmpeg"))
                    && arguments.contains(&"x11grab")
                    && arguments.iter().any(|argument| *argument == target);
                if is_capture {
                    matched.push(pid);
                }
            }
        }
        for pid in matched {
            unsafe {
                libc::kill(pid as libc::pid_t, libc::SIGTERM);
            }
        }
    }

    #[cfg(not(target_os = "linux"))]
    fn terminate_orphaned_capture(_display: &str) {}

    fn attach_reusable_session(
        &self,
        descriptor: &Value,
        profile_lock: File,
    ) -> Result<ManagedSession, String> {
        let session_id = descriptor["sessionId"]
            .as_str()
            .ok_or("Reusable desktop session ID is unavailable")?
            .to_owned();
        let display = descriptor["displayId"]
            .as_str()
            .ok_or("Reusable desktop display is unavailable")?
            .to_owned();
        let directory = PathBuf::from(
            descriptor["sessionDirectory"]
                .as_str()
                .ok_or("Reusable desktop session directory is unavailable")?,
        );
        if !directory.starts_with(
            self.root
                .join("profiles")
                .join(DEFAULT_PROFILE_ID)
                .join("sessions"),
        ) {
            return Err("Reusable desktop session directory is outside its profile".into());
        }
        let environment = descriptor["environment"]
            .as_str()
            .and_then(process::Environment::parse)
            .ok_or("Reusable desktop environment is unavailable")?;
        if descriptor["lifecycle"].as_str() != Some("reusable") {
            return Err("Reusable desktop lifecycle is invalid".into());
        }
        let workspace = PathBuf::from(
            descriptor["workspaceRoot"]
                .as_str()
                .ok_or("Reusable desktop workspace is unavailable")?,
        );
        let session_bus_address = descriptor["sessionBusAddress"]
            .as_str()
            .ok_or("Reusable desktop session bus is unavailable")?
            .to_owned();
        let cookie = descriptor["cookie"]
            .as_str()
            .ok_or("Reusable desktop Xauthority cookie is unavailable")?;
        let auth_cookie = input::decode_cookie(cookie)?;
        input::release_all(&display, &auth_cookie)
            .map_err(|error| format!("Releasing stale desktop input state: {}", error.message()))?;
        let frames = Arc::new(Mutex::new(Frames::default()));
        let auth_file = directory.join("Xauthority");
        Self::terminate_orphaned_capture(&display);
        let capture = match process::start_capture(&display, &auth_file, &auth_cookie, &frames) {
            Ok(capture) => Some(capture),
            Err(error) => {
                frames.lock().unwrap().error = Some(error);
                None
            }
        };
        let capture_started_at = capture.as_ref().map(|_| Instant::now());
        Ok(ManagedSession {
            id: session_id,
            display,
            environment,
            lifecycle: process::Lifecycle::Reusable,
            profile_id: Some(DEFAULT_PROFILE_ID.to_owned()),
            workspace,
            owner: SessionOwner::Attached,
            auth_cookie,
            directory,
            xvfb: None,
            desktop: None,
            capture,
            capture_started_at,
            capture_retry_at: None,
            frames,
            session_bus_address,
            _profile_lock: Some(profile_lock),
            accessibility_revision: random_accessibility_revision()?,
            accessibility_registry_ready: false,
            accessibility_targets: HashMap::new(),
            accessibility_windows: HashMap::new(),
            lease: match descriptor["lease"].as_str() {
                Some("human") => Lease::Human,
                Some("read-only") => Lease::ReadOnly,
                _ => Lease::Agent,
            },
            held_buttons: HashSet::new(),
            held_keys: HashSet::new(),
            scroll_x_remainder: 0.0,
            scroll_y_remainder: 0.0,
            last_launch_error: None,
        })
    }

    pub fn delete_profile(&self, profile_id: &str) -> Result<Value, String> {
        if profile_id != DEFAULT_PROFILE_ID {
            return Err("Only the default reusable desktop profile can be deleted".into());
        }
        let _control = self
            .control
            .lock()
            .map_err(|_| "Desktop control unavailable")?;
        let guard = self
            .session
            .lock()
            .map_err(|_| "Desktop state unavailable")?;
        if guard
            .as_ref()
            .is_some_and(|session| session.profile_id.as_deref() == Some(DEFAULT_PROFILE_ID))
        {
            return Err("Stop the reusable desktop before deleting its saved profile".into());
        }
        let profile = self.profile_dir();
        let _profile_lock = self.lock_managed_profile()?;
        if supervisor::status(&profile)?.is_some() {
            return Err("Stop the reusable desktop before deleting its saved profile".into());
        }
        match std::fs::symlink_metadata(&profile) {
            Ok(metadata) if metadata.file_type().is_symlink() => {
                return Err("Reusable desktop profile path must not be a symlink".into());
            }
            Ok(metadata) if metadata.is_dir() => {
                std::fs::remove_dir_all(&profile)
                    .map_err(|error| format!("Deleting reusable desktop profile: {error}"))?;
            }
            Ok(_) => return Err("Reusable desktop profile path is not a directory".into()),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(error) => return Err(format!("Checking reusable desktop profile: {error}")),
        }
        Ok(json!({"deleted":true,"profileId":DEFAULT_PROFILE_ID}))
    }

    pub fn stop(&self) -> Result<Value, String> {
        self.stop_scoped(None)
    }

    fn stop_scoped(&self, expected: Option<&str>) -> Result<Value, String> {
        self.restore_reusable_session()?;
        let _control = self
            .control
            .lock()
            .map_err(|_| "Desktop control unavailable")?;
        let mut guard = self
            .session
            .lock()
            .map_err(|_| "Desktop state unavailable")?;
        if expected.is_some_and(|id| guard.as_ref().is_none_or(|session| session.id != id)) {
            return Err("Desktop changed; inspect status before stopping it".into());
        }
        if guard
            .as_ref()
            .is_some_and(|session| session.lifecycle == process::Lifecycle::Reusable)
        {
            supervisor::stop(&self.profile_dir())?;
        }
        if guard.take().is_some() {
            *self
                .capture_session
                .lock()
                .unwrap_or_else(|error| error.into_inner()) = None;
            Ok(json!({"stopped":true}))
        } else {
            Err("No managed desktop session is running".into())
        }
    }

    pub fn gateway_shutdown(&self) {
        let Ok(_control) = self.control.lock() else {
            return;
        };
        let Ok(mut guard) = self.session.lock() else {
            return;
        };
        if let Some(session) = guard.as_mut()
            && session.lifecycle == process::Lifecycle::Reusable
        {
            let _ = input::release_held(
                &session.display,
                &session.auth_cookie,
                &session.held_buttons,
                &session.held_keys,
            );
            session.held_buttons.clear();
            session.held_keys.clear();
            let _ = supervisor::write_lease(&self.profile_dir(), session.lease.as_str());
        }
        if guard.take().is_some()
            && let Ok(mut capture_session) = self.capture_session.lock()
        {
            *capture_session = None;
        }
    }

    #[cfg(test)]
    pub fn set_lease(&self, action: &str) -> Result<Value, String> {
        self.set_lease_for_session(action, None)
    }

    pub fn set_lease_for_session(
        &self,
        action: &str,
        expected_session_id: Option<&str>,
    ) -> Result<Value, String> {
        self.restore_reusable_session()?;
        let _control = self
            .control
            .lock()
            .map_err(|_| "Desktop control unavailable")?;
        let mut guard = self
            .session
            .lock()
            .map_err(|_| "Desktop state unavailable")?;
        let session = guard
            .as_mut()
            .ok_or("No managed desktop session is running")?;
        if expected_session_id.is_some_and(|id| id != session.id) {
            return Err(
                "The managed desktop session changed; refresh before changing control".into(),
            );
        }
        match action {
            "take-control" => {
                input::release_held(
                    &session.display,
                    &session.auth_cookie,
                    &session.held_buttons,
                    &session.held_keys,
                )
                .map_err(|error| error.message().to_owned())?;
                session.held_buttons.clear();
                session.held_keys.clear();
                session.scroll_x_remainder = 0.0;
                session.scroll_y_remainder = 0.0;
                session.lease = Lease::Human;
                session.accessibility_revision = session.accessibility_revision.saturating_add(1);
                session.accessibility_targets.clear();
            }
            "return-to-agent" => {
                input::release_held(
                    &session.display,
                    &session.auth_cookie,
                    &session.held_buttons,
                    &session.held_keys,
                )
                .map_err(|error| error.message().to_owned())?;
                session.held_buttons.clear();
                session.held_keys.clear();
                session.scroll_x_remainder = 0.0;
                session.scroll_y_remainder = 0.0;
                session.lease = Lease::Agent;
                session.accessibility_revision = session.accessibility_revision.saturating_add(1);
                session.accessibility_targets.clear();
            }
            "read-only" => {
                input::release_held(
                    &session.display,
                    &session.auth_cookie,
                    &session.held_buttons,
                    &session.held_keys,
                )
                .map_err(|error| error.message().to_owned())?;
                session.held_buttons.clear();
                session.held_keys.clear();
                session.scroll_x_remainder = 0.0;
                session.scroll_y_remainder = 0.0;
                session.lease = Lease::ReadOnly;
                session.accessibility_revision = session.accessibility_revision.saturating_add(1);
                session.accessibility_targets.clear();
            }
            _ => return Err("unsupported desktop lease action".into()),
        }
        if session.lifecycle == process::Lifecycle::Reusable {
            supervisor::write_lease(&self.profile_dir(), session.lease.as_str())?;
        }
        Ok(json!({"lease":session.lease.as_str(),"sessionId":session.id}))
    }

    pub fn input(&self, role: Lease, value: &Value) -> Result<Value, InputError> {
        self.input_for_session(role, None, value)
    }

    /// Release transient XTest state after a realtime owner-input transport
    /// disappears. Unlike a lease change this does not transfer control; it is
    /// only the safety stop for keys or buttons whose release event was lost.
    fn release_input_for_session(&self, expected_session_id: &str) -> Result<Value, String> {
        let needs_restore = {
            let guard = self
                .session
                .lock()
                .map_err(|_| "Desktop state unavailable")?;
            match guard.as_ref() {
                Some(session) if session.id == expected_session_id => false,
                Some(_) => {
                    return Err(
                        "The managed desktop session changed before input could be released".into(),
                    );
                }
                None => true,
            }
        };
        if needs_restore {
            // A release can arrive just after Core restarted. Attaching the
            // surviving reusable session is useful there because attachment
            // itself releases any input left pressed by the crashed process.
            // When a different session is already loaded, however, the stale
            // release must not start or attach a replacement merely to fail.
            self.restore_reusable_session()?;
        }
        let _control = self
            .control
            .lock()
            .map_err(|_| "Desktop control unavailable")?;
        let mut guard = self
            .session
            .lock()
            .map_err(|_| "Desktop state unavailable")?;
        let session = guard
            .as_mut()
            .ok_or("No managed desktop session is running")?;
        if session.id != expected_session_id {
            return Err(
                "The managed desktop session changed before input could be released".into(),
            );
        }
        let buttons = session.held_buttons.len();
        let keys = session.held_keys.len();
        input::release_held(
            &session.display,
            &session.auth_cookie,
            &session.held_buttons,
            &session.held_keys,
        )
        .map_err(|error| error.message().to_owned())?;
        session.held_buttons.clear();
        session.held_keys.clear();
        session.scroll_x_remainder = 0.0;
        session.scroll_y_remainder = 0.0;
        session.accessibility_revision = session.accessibility_revision.saturating_add(1);
        session.accessibility_targets.clear();
        Ok(json!({
            "released":true,
            "sessionId":session.id,
            "buttons":buttons,
            "keys":keys,
        }))
    }

    fn input_for_session(
        &self,
        role: Lease,
        expected_session_id: Option<&str>,
        value: &Value,
    ) -> Result<Value, InputError> {
        self.input_for_session_with_policy(role, expected_session_id, value, true)
    }

    /// Inject input already authorized as the realtime owner's direct control.
    /// Marble arbitrates owner/agent possession above this private socket, so
    /// the Core agent lease must not make the owner's own keystrokes depend on
    /// a lease transfer that the Marble product does not use. A read-only
    /// desktop remains an explicit safety posture and still refuses input.
    fn owner_input_for_session(
        &self,
        expected_session_id: Option<&str>,
        value: &Value,
    ) -> Result<Value, InputError> {
        self.input_for_session_with_policy(Lease::Human, expected_session_id, value, false)
    }

    fn input_for_session_with_policy(
        &self,
        role: Lease,
        expected_session_id: Option<&str>,
        value: &Value,
        enforce_caller_lease: bool,
    ) -> Result<Value, InputError> {
        self.restore_reusable_session()
            .map_err(|_| InputError::Unavailable)?;
        let _control = self.control.lock().map_err(|_| InputError::Unavailable)?;
        let mut guard = self.session.lock().map_err(|_| InputError::Unavailable)?;
        let session = guard.as_mut().ok_or(InputError::NoSession)?;
        if expected_session_id.is_some_and(|expected| expected != session.id) {
            return Err(InputError::Invalid(
                "The managed desktop session changed; call desktop_status and observe again",
            ));
        }
        if enforce_caller_lease {
            require_lease(role, session.lease)?;
        } else if session.lease == Lease::ReadOnly {
            return Err(InputError::LeaseConflict("read-only"));
        }
        let action = value
            .get("action")
            .and_then(Value::as_str)
            .ok_or(InputError::Invalid("Missing action"))?;
        let verify_focus = verify_focus_enabled(value);
        let xauthority = session.directory.join("Xauthority");
        let keyboard_input = matches!(action, "key" | "key-tap" | "key-chord" | "text");
        let requested_app = value.get("app").and_then(Value::as_str).map(str::to_owned);
        let mut requested_window_id = None;
        if let Some(app) = requested_app.as_deref() {
            let windows = windows::window_list(&session.display, &xauthority).unwrap_or_default();
            requested_window_id = windows
                .iter()
                .rev()
                .find(|window| {
                    window["visible"].as_bool() != Some(false)
                        && window["app"]
                            .as_str()
                            .is_some_and(|candidate| same_desktop_app(candidate, app))
                })
                .and_then(|window| window["id"].as_str().map(str::to_owned));
            let Some(window_id) = requested_window_id.clone() else {
                return Ok(json!({
                    "sent": false,
                    "lease": session.lease.as_str(),
                    "reason": format!("no visible window matches app {app}; list windows and use its current app id"),
                }));
            };
            if windows::focused_window(&session.display, &xauthority).is_none_or(|focused| {
                !same_desktop_app(focused["app"].as_str().unwrap_or_default(), app)
            }) && let Some(id) = u64::from_str_radix(window_id.trim_start_matches("0x"), 16).ok()
            {
                let _ = windows::focus_window(&session.display, &xauthority, id);
                // Focus activation is asynchronous in the window manager. Give
                // it a bounded chance to land before deciding input cannot be
                // targeted, rather than treating one 120 ms scheduling delay as
                // a permanent focus failure.
                for _ in 0..6 {
                    if windows::focused_window(&session.display, &xauthority).is_some_and(
                        |focused| {
                            same_desktop_app(focused["app"].as_str().unwrap_or_default(), app)
                        },
                    ) {
                        break;
                    }
                    thread::sleep(Duration::from_millis(80));
                }
            }
        }
        let before_focus = if keyboard_input && verify_focus {
            windows::focused_window(&session.display, &xauthority)
        } else {
            None
        };
        if keyboard_input && verify_focus {
            if before_focus.is_none() {
                return Ok(json!({
                    "sent": false,
                    "lease": session.lease.as_str(),
                    "reason": "no desktop window is focused, so keyboard input was not injected",
                }));
            }
            if let Some(app) = requested_app.as_deref()
                && !before_focus
                    .as_ref()
                    .and_then(|focused| focused["app"].as_str())
                    .is_some_and(|focused| same_desktop_app(focused, app))
            {
                return Ok(json!({
                    "sent": false,
                    "lease": session.lease.as_str(),
                    "reason": format!("the focused window is not {app}, so keyboard input was not injected"),
                    "focusedApp": before_focus.as_ref().and_then(|focused| focused["app"].as_str()).unwrap_or_default(),
                }));
            }
        }
        if action == "scroll" {
            input::coordinates(value)?;
            let (delta_x, next_x) = scroll_ticks(
                value.get("deltaX").and_then(Value::as_f64).unwrap_or(0.0),
                session.scroll_x_remainder,
            )?;
            let (delta_y, next_y) = scroll_ticks(
                value.get("deltaY").and_then(Value::as_f64).unwrap_or(0.0),
                session.scroll_y_remainder,
            )?;
            if delta_x == 0 && delta_y == 0 {
                session.scroll_x_remainder = next_x;
                session.scroll_y_remainder = next_y;
                return Ok(json!({"sent":true,"lease":session.lease.as_str()}));
            }
            let normalized = json!({"action":"scroll","x":value["x"],"y":value["y"],"deltaX":delta_x,"deltaY":delta_y});
            input::inject(&session.display, &session.auth_cookie, action, &normalized)?;
            session.scroll_x_remainder = next_x;
            session.scroll_y_remainder = next_y;
        } else {
            input::inject(&session.display, &session.auth_cookie, action, value)?;
        }
        match action {
            "pointer-button" => {
                let button = input::button_id(value["button"].as_str().unwrap_or_default())
                    .ok_or(InputError::Invalid("button must be left, middle, or right"))?;
                if value["pressed"] == true {
                    session.held_buttons.insert(button);
                } else {
                    session.held_buttons.remove(&button);
                }
            }
            "key" => {
                let key = value["key"]
                    .as_str()
                    .ok_or(InputError::Invalid("key must be a string"))?;
                let held_key = input::key_name(key).unwrap_or(key);
                if value["pressed"] == true {
                    session.held_keys.insert(held_key.to_owned());
                } else {
                    session.held_keys.remove(held_key);
                }
            }
            _ => {}
        }
        session.accessibility_revision = session.accessibility_revision.saturating_add(1);
        session.accessibility_targets.clear();
        if keyboard_input && verify_focus {
            thread::sleep(Duration::from_millis(80));
            let focus_may_change = keyboard_input_may_move_focus(action, value);
            let after_focus = windows::focused_window(&session.display, &xauthority);
            let focused_app = after_focus
                .as_ref()
                .and_then(|focused| focused["app"].as_str())
                .unwrap_or_default();
            if after_focus.is_none() && !focus_may_change {
                // Focus was verified immediately before injection, so the input
                // reached that window. A window that then vanishes almost always
                // closed BECAUSE of the input — "exit" in a shell, Enter on a
                // confirm dialog. Reporting failure here would induce a blind
                // duplicate retype into whatever window took focus next.
                return Ok(json!({
                    "sent": true,
                    "lease": session.lease.as_str(),
                    "focusWarning": "no window held focus afterwards; the target window likely closed in response to the input. Verify with a screenshot before sending more input.",
                }));
            }
            if let Some(app) = requested_app.as_deref()
                && !focus_may_change
                && !same_desktop_app(focused_app, app)
            {
                // Focus landing on another application means the input missed
                // only when the window it was typed into still exists. When
                // that window is gone, the input itself closed it — Enter on a
                // confirm dialog hands focus to whatever was underneath — and
                // reporting failure would induce a blind duplicate retype.
                let before_window_id = before_focus
                    .as_ref()
                    .and_then(|focused| focused["id"].as_str());
                let target_window_gone = before_window_id.is_some_and(|before_id| {
                    windows::window_list(&session.display, &xauthority)
                        .unwrap_or_default()
                        .iter()
                        .all(|window| window["id"].as_str() != Some(before_id))
                });
                if target_window_gone {
                    return Ok(json!({
                        "sent": true,
                        "lease": session.lease.as_str(),
                        "focusWarning": format!("the target window closed in response to the input and focus moved to {focused_app}. Verify with a screenshot before sending more input."),
                        "focusedApp": focused_app,
                    }));
                }
                return Ok(json!({
                    "sent": false,
                    "lease": session.lease.as_str(),
                    "reason": format!("focus moved to {focused_app} during input, so part of it may not have reached {app}. Do not blindly retype the whole input: take a screenshot and resend only what is missing."),
                    "focusedApp": focused_app,
                }));
            }
        }
        if verify_focus {
            let focused = windows::focused_window(&session.display, &xauthority);
            Ok(json!({
                "sent": true,
                "lease": session.lease.as_str(),
                "focusedApp": focused.as_ref().and_then(|window| window["app"].as_str()).unwrap_or_default(),
                "focusedWindowId": focused.as_ref().and_then(|window| window["id"].as_str()).unwrap_or_default(),
                "targetWindowId": requested_window_id.as_deref().unwrap_or_default(),
            }))
        } else {
            Ok(json!({
                "sent": true,
                "lease": session.lease.as_str(),
                "targetWindowId": requested_window_id.as_deref().unwrap_or_default(),
            }))
        }
    }

    #[cfg(test)]
    pub fn observe_accessibility(
        &self,
        expected_session_id: Option<&str>,
        query: Option<&str>,
    ) -> Result<Value, String> {
        self.observe_accessibility_scoped(expected_session_id, query, None)
    }

    pub fn observe_accessibility_scoped(
        &self,
        expected_session_id: Option<&str>,
        query: Option<&str>,
        requested_window_id: Option<&str>,
    ) -> Result<Value, String> {
        self.observe_accessibility_for(expected_session_id, query, requested_window_id, false)
    }

    fn observe_accessibility_for(
        &self,
        expected_session_id: Option<&str>,
        query: Option<&str>,
        requested_window_id: Option<&str>,
        label_scan: bool,
    ) -> Result<Value, String> {
        self.restore_reusable_session()?;
        let (session_id, session_bus_address, revision, window_root) = {
            let mut guard = self
                .session
                .lock()
                .map_err(|_| "Desktop state unavailable")?;
            let session = guard
                .as_mut()
                .ok_or("No managed desktop session is running")?;
            if expected_session_id.is_some_and(|expected| expected != session.id) {
                return Err(
                    "The managed desktop session changed; call desktop_status and observe again"
                        .into(),
                );
            }
            let window_root = if let Some(window_id) = requested_window_id {
                Some(
                    session
                        .accessibility_windows
                        .get(window_id)
                        .cloned()
                        .ok_or(STALE_WINDOW_SELECTOR_RECOVERY)?,
                )
            } else {
                None
            };
            session.accessibility_revision = session.accessibility_revision.saturating_add(1);
            session.accessibility_targets.clear();
            (
                session.id.clone(),
                session.session_bus_address.clone(),
                session.accessibility_revision,
                window_root,
            )
        };
        // D-Bus can take up to two seconds. Keep the manager mutex free so
        // frame/status requests and human input are not held behind AT-SPI.
        let snapshot = accessibility::observe_scoped(
            &session_bus_address,
            &session_id,
            revision,
            query,
            window_root,
            label_scan,
        )?;
        let mut guard = self
            .session
            .lock()
            .map_err(|_| "Desktop state unavailable")?;
        let session = guard
            .as_mut()
            .filter(|session| {
                session.id == session_id && session.accessibility_revision == revision
            })
            .ok_or("Accessibility observation changed while it was running; observe again")?;
        session.accessibility_targets = snapshot.targets;
        session.accessibility_registry_ready |= accessibility_registry_is_ready(&snapshot.value);
        if requested_window_id.is_some() {
            session.accessibility_windows.extend(snapshot.windows);
            let mut retained = 0usize;
            session.accessibility_windows.retain(|window_id, _| {
                if Some(window_id.as_str()) == requested_window_id {
                    true
                } else if retained < MAX_CACHED_ACCESSIBILITY_WINDOWS - 1 {
                    retained += 1;
                    true
                } else {
                    false
                }
            });
        } else {
            session.accessibility_windows = snapshot.windows;
        }
        Ok(snapshot.value)
    }

    pub fn act_accessibility(&self, value: &Value) -> Result<Value, String> {
        self.restore_reusable_session()?;
        let control = self
            .control
            .lock()
            .map_err(|_| "Desktop control unavailable")?;
        let (session_id, session_bus_address, revision, target, action, text) = {
            let mut guard = self
                .session
                .lock()
                .map_err(|_| "Desktop state unavailable")?;
            let session = guard
                .as_mut()
                .ok_or("No managed desktop session is running")?;
            let caller_session = value
                .get("sessionId")
                .and_then(Value::as_str)
                .ok_or("sessionId is required from desktop_observe")?;
            if caller_session != session.id {
                return Err(
                    "The managed desktop session changed; call desktop_status and observe again"
                        .into(),
                );
            }
            require_lease(Lease::Agent, session.lease)
                .map_err(|error| error.message().to_owned())?;
            let supplied_revision = value
                .get("revision")
                .and_then(Value::as_u64)
                .ok_or("revision is required from desktop_observe")?;
            if supplied_revision != session.accessibility_revision {
                return Err("Accessibility target is stale; call desktop_observe again".into());
            }
            let target_id = value
                .get("targetId")
                .and_then(Value::as_str)
                .ok_or("targetId is required from desktop_observe")?;
            let target = session
                .accessibility_targets
                .get(target_id)
                .cloned()
                .ok_or("Accessibility target is stale; call desktop_observe again")?;
            let action = DesktopAction::parse(
                value
                    .get("action")
                    .and_then(Value::as_str)
                    .ok_or("action is required")?,
            )?;
            let text = value.get("text").and_then(Value::as_str).map(str::to_owned);
            // The control layer keys desktop grants on the application the
            // caller names. That claim is only meaningful when the target
            // actually lives in that application's window, so a mismatched
            // pair is refused here rather than letting one app's grant reach
            // another app's controls.
            if let Some(claimed_app) = value
                .get("app")
                .and_then(Value::as_str)
                .filter(|app| !app.trim().is_empty())
            {
                let window_application = target.owning_window_object.as_ref().and_then(|object| {
                    session
                        .accessibility_windows
                        .values()
                        .find(|root| &root.object == object)
                        .map(|root| root.application.clone())
                });
                if let Some(window_application) = window_application
                    && !same_desktop_app(&window_application, claimed_app)
                {
                    return Err(format!(
                        "the accessibility target belongs to {window_application}, not {claimed_app}; observe that application again and use its own targets"
                    ));
                }
            }
            // Reserve a new revision so every target from the old tree is
            // stale as soon as this action starts.
            session.accessibility_revision = session.accessibility_revision.saturating_add(1);
            session.accessibility_targets.clear();
            (
                session.id.clone(),
                session.session_bus_address.clone(),
                session.accessibility_revision,
                target,
                action,
                text,
            )
        };
        let result = accessibility::act(
            &session_bus_address,
            &target,
            action.as_str(),
            text.as_deref(),
        );
        drop(control);
        // Bounded post-action wait for typed actions before the refreshed
        // observation reaches the caller.
        if matches!(action, DesktopAction::Focus | DesktopAction::SetText) {
            post_action_wait_until(
                || match &result {
                    Ok(value) => value
                        .get("verified")
                        .and_then(Value::as_bool)
                        .unwrap_or(false),
                    Err(_) => false,
                },
                Duration::from_secs(2),
            );
        }
        // Refresh without holding manager/control locks. Concurrent input or
        // observation advances the revision and prevents a stale commit.
        let observation = accessibility::observe(&session_bus_address, &session_id, revision, None);
        let mut guard = self
            .session
            .lock()
            .map_err(|_| "Desktop state unavailable")?;
        let current = guard.as_mut().filter(|session| {
            session.id == session_id && session.accessibility_revision == revision
        });
        let mut result = result?;
        if let (Some(session), Ok(snapshot)) = (current, observation) {
            session.accessibility_targets = snapshot.targets;
            session.accessibility_windows = snapshot.windows;
            if let Some(result) = result.as_object_mut() {
                result.insert("observation".into(), snapshot.value);
            }
        } else if let Some(result) = result.as_object_mut() {
            result.insert(
                "observationUnavailable".into(),
                json!("The desktop changed during this action. Call desktop_observe before continuing."),
            );
        }
        Ok(result)
    }

    /// Return only regions differing from this viewer's acknowledged image.
    pub fn frame_updates(&self, request: &[u8]) -> Result<Option<Value>, String> {
        let request: updates::Request =
            serde_json::from_slice(request).map_err(|_| "Invalid desktop update checkpoint")?;
        request.validate()?;
        let Some((session, _, seq, time_ms, frame)) = self.frame_after_for_session(
            Some(&request.session_id),
            request.after,
            Duration::from_millis(350),
        )?
        else {
            return Ok(None);
        };
        let previous = self
            .region_checkpoints
            .lock()
            .map_err(|_| "Desktop checkpoints unavailable")?
            .get(&session, request.after);
        let (update, hashes) = updates::encode(&session, seq, time_ms, &frame.rgb, &previous)?;
        let guard = self
            .session
            .lock()
            .map_err(|_| "Desktop state unavailable")?;
        if guard.as_ref().is_none_or(|current| current.id != session) {
            return Err("Desktop session changed during update encoding".into());
        }
        self.region_checkpoints
            .lock()
            .map_err(|_| "Desktop checkpoints unavailable")?
            .insert(&session, seq, hashes);
        Ok(Some(update))
    }

    /// Like `frame_after`, plus how old the frame is when it leaves and how long JPEG encoding took,
    /// so viewers can see where desktop latency comes from. A frame whose picture still matches
    /// `unchanged` comes back without JPEG bytes, so a viewer that already shows it costs no encode.
    pub fn timed_frame_after_unless(
        &self,
        after: u64,
        timeout: Duration,
        unchanged: Option<u64>,
    ) -> Result<Option<TimedFrame>, String> {
        self.frame_after_for_session(None, after, timeout)
            .and_then(|frame| {
                frame
                    .map(|(_, _, seq, captured, frame)| {
                        if unchanged == Some(frame.content) {
                            return Ok(TimedFrame {
                                seq,
                                time_ms: captured,
                                jpeg: Vec::new(),
                                encode_ms: 0,
                                age_ms: 0,
                                content: frame.content,
                            });
                        }
                        let encoding = Instant::now();
                        let jpeg = frame.jpeg()?.to_vec();
                        Ok(TimedFrame {
                            seq,
                            time_ms: captured,
                            encode_ms: encoding.elapsed().as_millis() as u64,
                            age_ms: frame.captured_at.elapsed().as_millis() as u64,
                            content: frame.content,
                            jpeg,
                        })
                    })
                    .transpose()
            })
    }

    pub fn frame_after(
        &self,
        after: u64,
        timeout: Duration,
    ) -> Result<Option<(u64, u64, Vec<u8>)>, String> {
        self.frame_after_for_session(None, after, timeout)
            .and_then(|frame| {
                frame
                    .map(|(_, _, seq, captured, frame)| Ok((seq, captured, frame.jpeg()?.to_vec())))
                    .transpose()
            })
    }

    fn ensure_capture(&self) -> Result<(), String> {
        let _control = self
            .control
            .lock()
            .map_err(|_| "Desktop control unavailable")?;
        let mut guard = self
            .session
            .lock()
            .map_err(|_| "Desktop state unavailable")?;
        let Some(session) = guard.as_mut() else {
            return Err("No managed desktop session is running".into());
        };
        let capture_exited = session
            .capture
            .as_mut()
            .is_some_and(capture::Capture::exited);
        let capture_bad = capture_exited || {
            let frames = session
                .frames
                .lock()
                .map_err(|_| "Desktop frame state unavailable")?;
            frames.error.is_some()
                || frames
                    .current
                    .as_ref()
                    .is_some_and(|frame| frame.captured_at.elapsed() > FRAME_STALE_AFTER)
                || (frames.current.is_none()
                    && session
                        .capture_started_at
                        .is_some_and(|started| started.elapsed() > Duration::from_secs(10)))
        };
        if !capture_bad {
            return Ok(());
        }
        let now = Instant::now();
        if session
            .capture_retry_at
            .is_some_and(|retry_at| retry_at > now)
        {
            return Err("Desktop capture is restarting".into());
        }
        if let Some(mut capture) = session.capture.take() {
            capture.terminate();
        }
        session.frames.lock().unwrap().error = None;
        let auth_file = session.directory.join("Xauthority");
        let auth_cookie = session.auth_cookie;
        match process::start_capture(
            &session.display.clone(),
            &auth_file,
            &auth_cookie,
            &session.frames,
        ) {
            Ok(capture) => {
                session.capture = Some(capture);
                session.capture_started_at = Some(Instant::now());
                session.capture_retry_at = None;
                Ok(())
            }
            Err(error) => {
                session.capture_retry_at = Some(now + Duration::from_secs(5));
                session.frames.lock().unwrap().error = Some(error.clone());
                Err(error)
            }
        }
    }

    fn frame_after_for_session(
        &self,
        expected_session_id: Option<&str>,
        after: u64,
        timeout: Duration,
    ) -> Result<Option<VerifiedDesktopFrame>, String> {
        if self
            .capture_session
            .lock()
            .map_err(|_| "Desktop capture state unavailable")?
            .is_none()
        {
            self.restore_reusable_session()?;
            self.ensure_capture()?;
        }
        let (session_id, frame_state) = {
            let guard = self
                .capture_session
                .lock()
                .map_err(|_| "Desktop capture state unavailable")?;
            let session = guard
                .as_ref()
                .ok_or("No managed desktop session is running")?;
            if expected_session_id.is_some_and(|expected| expected != session.id) {
                return Err(
                    "The managed desktop session changed; call desktop_status and observe again"
                        .into(),
                );
            }
            (session.id.clone(), session.frames.clone())
        };
        let capture_healthy = {
            let frames = frame_state
                .lock()
                .map_err(|_| "Desktop frame state unavailable")?;
            frames.error.is_none()
                && frames
                    .current
                    .as_ref()
                    .is_some_and(|frame| frame.captured_at.elapsed() <= FRAME_STALE_AFTER)
        };
        if !capture_healthy {
            // Capture recovery and lifecycle attachment intentionally remain
            // serialized with input. Once the feed is healthy, however, the
            // read-only frame path below must not queue behind a long drag.
            self.restore_reusable_session()?;
            self.ensure_capture()?;
        }
        let deadline = Instant::now() + timeout;
        let mut frames = frame_state
            .lock()
            .map_err(|_| "Desktop frame state unavailable")?;
        let result = loop {
            if STOPPING.load(std::sync::atomic::Ordering::Acquire) {
                return Err("Connect desktop service is stopping".into());
            }
            if let Some(frame) = frames.current.as_ref().filter(|frame| frame.seq > after) {
                if frame.captured_at.elapsed() > FRAME_STALE_AFTER {
                    return Err("Desktop frame source is stale".into());
                }
                break Some((frame.seq, frame.since_start_ms, frame.clone()));
            }
            if let Some(error) = frames.error.as_ref() {
                return Err(error.clone());
            }
            let remaining = deadline.saturating_duration_since(Instant::now());
            if remaining.is_zero() {
                return Ok(None);
            }
            let changed = frames.changed.clone();
            let (next, _) = changed
                .wait_timeout(frames, remaining)
                .map_err(|_| "Desktop frame state unavailable")?;
            frames = next;
        };
        let guard = self
            .capture_session
            .lock()
            .map_err(|_| "Desktop capture state unavailable")?;
        let session = guard
            .as_ref()
            .filter(|session| {
                session.id == session_id && Arc::ptr_eq(&session.frames, &frame_state)
            })
            .ok_or("Managed desktop session changed while waiting for a frame")?;
        Ok(result.map(|(seq, captured, jpeg)| {
            (
                session.id.clone(),
                session.workspace.clone(),
                seq,
                captured,
                jpeg,
            )
        }))
    }

    fn frame_after_unless_content_for_session(
        &self,
        expected_session_id: Option<&str>,
        after: u64,
        timeout: Duration,
        skip_content: u64,
    ) -> Result<Option<VerifiedDesktopFrame>, String> {
        let deadline = Instant::now() + timeout;
        let mut after = after;
        loop {
            let remaining = deadline.saturating_duration_since(Instant::now());
            if remaining.is_zero() {
                return Ok(None);
            }
            let Some(frame) =
                self.frame_after_for_session(expected_session_id, after, remaining)?
            else {
                return Ok(None);
            };
            if frame.4.content == skip_content {
                after = frame.2;
                continue;
            }
            return Ok(Some(frame));
        }
    }

    fn encode_video_frame(
        &self,
        session_id: &str,
        frame: &capture::Frame,
        bitrate: u32,
        force_keyframe: bool,
    ) -> Result<video::EncodedVideoFrame, String> {
        let mut guard = self
            .video_encoder
            .lock()
            .map_err(|_| "Desktop video encoder unavailable")?;
        if guard
            .as_ref()
            .is_none_or(|(encoder_session, _)| encoder_session != session_id)
        {
            // A replacement desktop starts a new decoder chain on every
            // realtime consumer. Never let its first compressed frame reference
            // pixels from the session it replaced.
            *guard = Some((session_id.to_owned(), video::H264Encoder::new(bitrate)?));
        }
        let Some((_, encoder)) = guard.as_mut() else {
            return Err("Desktop video encoder unavailable".into());
        };
        encoder.encode(&frame.rgb, frame.since_start_ms, bitrate, force_keyframe)
    }

    /// Wait for a changed capture frame and return it as one low-latency H.264
    /// access unit. The capture sequence still advances while the picture is
    /// identical; `skip_content` keeps those repeated captures on the host so
    /// an idle desktop does not consume encoder CPU or network bandwidth.
    fn video_frame_after_for_session(
        &self,
        expected_session_id: Option<&str>,
        after: u64,
        timeout: Duration,
        skip_content: Option<u64>,
        bitrate: u32,
        force_keyframe: bool,
    ) -> Result<Option<Value>, String> {
        let deadline = Instant::now() + timeout;
        let mut after = after;
        loop {
            let remaining = deadline.saturating_duration_since(Instant::now());
            if remaining.is_zero() {
                return Ok(None);
            }
            let Some((session_id, workspace_root, seq, captured, frame)) =
                self.frame_after_for_session(expected_session_id, after, remaining)?
            else {
                return Ok(None);
            };
            if !force_keyframe && skip_content == Some(frame.content) {
                after = seq;
                continue;
            }
            let encoded = self.encode_video_frame(&session_id, &frame, bitrate, force_keyframe)?;
            let skipped = encoded.skipped || encoded.bitstream.is_empty();
            return Ok(Some(json!({
                "sessionId": session_id,
                "workspaceRoot": workspace_root,
                "seq": seq,
                "content": frame.content,
                "capturedAtMs": captured,
                "capturedAgeMs": frame.captured_at.elapsed().as_millis(),
                "width": WIDTH,
                "height": HEIGHT,
                "fps": video::VIDEO_FPS,
                "bitrate": bitrate,
                "keyframe": encoded.keyframe,
                "skipped": skipped,
                "convertMs": encoded.convert_ms,
                "encodeMs": encoded.encode_ms,
                "h264": if skipped {
                    String::new()
                } else {
                    base64::engine::general_purpose::STANDARD.encode(encoded.bitstream)
                },
            })));
        }
    }

    /// Run the private, same-uid bridge used by Core's agent tools. It never
    /// listens on TCP and exposes only input and status operations.
    pub fn serve_agent_socket(self: Arc<Self>) -> Result<(), String> {
        let path = crate::config::data_dir().join(LEASE_SOCKET);
        self.serve_agent_socket_at(path)
    }

    pub fn serve_agent_socket_at(self: Arc<Self>, path: PathBuf) -> Result<(), String> {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent).map_err(|e| e.to_string())?;
        }
        let lock_path = crate::config::data_dir().join("desktop-agent.lock");
        let mut options = std::fs::OpenOptions::new();
        options
            .read(true)
            .write(true)
            .create(true)
            .mode(0o600)
            .custom_flags(libc::O_NOFOLLOW | libc::O_CLOEXEC);
        let agent_lock = options
            .open(&lock_path)
            .map_err(|error| format!("Opening desktop agent lock: {error}"))?;
        fs2::FileExt::try_lock_exclusive(&agent_lock)
            .map_err(|_| "Another desktop agent already serves this host".to_owned())?;
        if UnixStream::connect(&path).is_ok() {
            return Err("Desktop agent socket is already served".into());
        }
        if let Ok(meta) = std::fs::symlink_metadata(&path) {
            if !meta.file_type().is_socket() {
                return Err("Desktop agent socket path is occupied by a non-socket".into());
            }
            std::fs::remove_file(&path).map_err(|e| e.to_string())?;
        }
        let listener =
            UnixListener::bind(&path).map_err(|e| format!("Desktop agent socket: {e}"))?;
        listener.set_nonblocking(true).map_err(|e| e.to_string())?;
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600))
            .map_err(|e| e.to_string())?;
        while !STOPPING.load(std::sync::atomic::Ordering::Acquire) {
            match listener.accept() {
                Ok((stream, _)) => {
                    let desktop = self.clone();
                    thread::spawn(move || {
                        let _ = handle_agent_request(stream, desktop);
                    });
                }
                Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {
                    thread::sleep(Duration::from_millis(30));
                }
                Err(error) if error.kind() == std::io::ErrorKind::Interrupted => {}
                Err(error) => return Err(format!("Desktop agent socket stopped: {error}")),
            }
        }
        drop(listener);
        if std::fs::symlink_metadata(&path).is_ok_and(|meta| meta.file_type().is_socket()) {
            let _ = std::fs::remove_file(path);
        }
        Ok(())
    }

    pub fn agent_input(value: &Value) -> Result<Value, String> {
        Self::agent_request(&json!({"action":"input","value":value}))
    }

    pub(crate) fn agent_status() -> Result<Value, String> {
        Self::agent_request(&json!({"action":"status"}))
    }

    pub(crate) fn agent_control(value: &Value) -> Result<Value, String> {
        Self::agent_request(value)
    }

    pub(crate) fn agent_start() -> Result<Value, String> {
        Self::agent_request(&json!({"action":"start"}))
    }

    pub fn agent_files(value: &Value, workspace: &Path) -> Result<Value, String> {
        Self::agent_request(&json!({"action":"files","value":value,"workspace":workspace}))
    }

    pub fn agent_record(value: &Value) -> Result<Value, String> {
        Self::agent_request(&json!({"action":"record","value":value}))
    }

    pub fn agent_windows(value: &Value) -> Result<Value, String> {
        Self::agent_request(&json!({"action":"windows","value":value}))
    }

    pub fn agent_clipboard(value: &Value, workspace: &Path) -> Result<Value, String> {
        Self::agent_request(&json!({"action":"clipboard","value":value,"workspace":workspace}))
    }

    pub fn agent_launch_app(value: &Value) -> Result<Value, String> {
        Self::agent_request(&json!({"action":"launch_app","value":value}))
    }

    pub fn agent_observe(value: &Value) -> Result<Value, String> {
        Self::agent_request(&json!({"action":"observe","value":value}))
    }

    pub fn agent_act(value: &Value) -> Result<Value, String> {
        Self::agent_request(&json!({"action":"act","value":value}))
    }

    fn launch_app(&self, value: &Value) -> Result<Value, String> {
        let object = value
            .as_object()
            .ok_or("desktop_launch_app arguments must be an object")?;
        if object.keys().any(|key| {
            !matches!(
                key.as_str(),
                "action" | "sessionId" | "desktopEntryId" | "command"
            )
        }) {
            return Err("desktop_launch_app does not accept extra arguments".into());
        }
        let action = value
            .get("action")
            .and_then(Value::as_str)
            .ok_or("action must be list or launch; missing action.")?;
        let expected_session_id = value
            .get("sessionId")
            .and_then(Value::as_str)
            .ok_or("sessionId is required from desktop_status")?;
        match action {
            "list" if value.get("desktopEntryId").is_some() || value.get("command").is_some() => {
                return Err(
                    "desktopEntryId and command are only valid when action is launch".into(),
                );
            }
            "launch"
                if value
                    .get("desktopEntryId")
                    .and_then(Value::as_str)
                    .is_some()
                    == value.get("command").and_then(Value::as_str).is_some() =>
            {
                return Err(
                    "exactly one of desktopEntryId or command is required when action is launch"
                        .into(),
                );
            }
            "list" | "launch" => {}
            other => {
                return Err(format!(
                    "action must be list or launch; got {other:?}.{}",
                    crate::tools::did_you_mean(other, &["list", "launch"])
                ));
            }
        }
        self.restore_reusable_session()?;
        if action == "launch" {
            self.ensure_accessibility_registry_ready(expected_session_id)?;
        }
        let _control = self
            .control
            .lock()
            .map_err(|_| "Desktop control unavailable")?;
        let (session_id, context, lease) = {
            let guard = self
                .session
                .lock()
                .map_err(|_| "Desktop state unavailable")?;
            let session = guard
                .as_ref()
                .ok_or("No managed desktop session is running")?;
            if expected_session_id != session.id {
                return Err(
                    "The managed desktop session changed; call desktop_status and retry".into(),
                );
            }
            let home = match session.lifecycle {
                process::Lifecycle::Disposable => session.directory.join("home"),
                process::Lifecycle::Reusable => self.profile_dir().join("home"),
            };
            let atspi_bus_address =
                std::fs::read_to_string(session.directory.join("atspi-bus.address"))
                    .map_err(|_| "Managed desktop AT-SPI bus address is unavailable".to_owned())?;
            let atspi_bus_address = atspi_bus_address.trim().to_owned();
            if atspi_bus_address.is_empty()
                || atspi_bus_address.len() > 4096
                || !atspi_bus_address.starts_with("unix:")
                || atspi_bus_address.contains(['\n', '\r'])
            {
                return Err("Managed desktop AT-SPI bus address is invalid".into());
            }
            (
                session.id.clone(),
                apps::LaunchContext {
                    environment: session.environment,
                    display: session.display.clone(),
                    home,
                    session_directory: session.directory.clone(),
                    session_id: session.id.clone(),
                    xauthority: session.directory.join("Xauthority"),
                    runtime_directory: session.directory.join("runtime"),
                    session_bus_address: session.session_bus_address.clone(),
                    atspi_bus_address,
                },
                session.lease,
            )
        };
        match action {
            "list" => {
                let listed = apps::list(&context.home, context.environment);
                Ok(json!({
                    "sessionId": session_id,
                    "applications": listed["applications"],
                    "truncated": listed["truncated"]
                }))
            }
            "launch" => {
                require_lease(Lease::Agent, lease).map_err(|error| error.message().to_owned())?;
                let outcome = if let Some(command) = value.get("command").and_then(Value::as_str) {
                    apps::launch_command(&context, command)
                } else {
                    let entry_id = value
                        .get("desktopEntryId")
                        .and_then(Value::as_str)
                        .ok_or("desktopEntryId is required when action is launch")?;
                    apps::launch(&context, entry_id)
                };
                if let Ok(mut guard) = self.session.lock()
                    && let Some(session) = guard.as_mut()
                    && session.id == session_id
                {
                    session.last_launch_error = outcome.as_ref().err().map(ToString::to_string);
                }
                let mut result = outcome?;
                if let Some(object) = result.as_object_mut() {
                    object.insert("sessionId".into(), json!(session_id));
                }
                Ok(result)
            }
            other => Err(format!(
                "action must be list or launch; got {other:?}.{}",
                crate::tools::did_you_mean(other, &["list", "launch"])
            )),
        }
    }

    fn ensure_accessibility_registry_ready(&self, expected_session_id: &str) -> Result<(), String> {
        let _initializing = self
            .accessibility_registry_init
            .lock()
            .map_err(|_| "Desktop accessibility initialization unavailable")?;
        let ready = {
            let guard = self
                .session
                .lock()
                .map_err(|_| "Desktop state unavailable")?;
            let session = guard
                .as_ref()
                .ok_or("No managed desktop session is running")?;
            if session.id != expected_session_id {
                return Err(
                    "The managed desktop session changed; call desktop_status and retry".into(),
                );
            }
            require_lease(Lease::Agent, session.lease)
                .map_err(|error| error.message().to_owned())?;
            session.accessibility_registry_ready
        };
        if ready {
            return Ok(());
        }

        // The first AT-SPI request activates the private registry. Doing one
        // bounded observation before starting an app lets its accessibility
        // bridge connect to a ready registry instead of racing activation.
        let snapshot =
            match self.observe_accessibility_scoped(Some(expected_session_id), None, None) {
                Ok(snapshot) => snapshot,
                Err(error) => {
                    let guard = self
                        .session
                        .lock()
                        .map_err(|_| "Desktop state unavailable")?;
                    if guard.as_ref().is_some_and(|session| {
                        session.id == expected_session_id && session.accessibility_registry_ready
                    }) {
                        return Ok(());
                    }
                    return Err(error);
                }
            };
        if !accessibility_registry_is_ready(&snapshot) {
            return Err(
                "The managed desktop accessibility registry is not ready; observe the desktop and retry the launch".into(),
            );
        }
        Ok(())
    }

    fn agent_frame(session_id: &str, region: &Value) -> Result<Value, String> {
        Self::agent_request(&json!({"action":"frame","sessionId":session_id,"region":region}))
    }

    fn agent_request(request: &Value) -> Result<Value, String> {
        let mut stream = UnixStream::connect(crate::config::data_dir().join(LEASE_SOCKET))
            .map_err(|e| format!("Connect desktop service is unavailable: {e}"))?;
        stream
            .set_read_timeout(Some(Duration::from_secs(
                match request["action"].as_str() {
                    Some("start" | "start_selected" | "stop") => 90,
                    // A launch can legitimately spend 8 seconds in its starter
                    // and another 20 waiting for a slow first browser window;
                    // the caller must not abandon an otherwise healthy launch.
                    Some("launch_app") => 40,
                    _ => 12,
                },
            )))
            .map_err(|e| e.to_string())?;
        stream
            .set_write_timeout(Some(Duration::from_secs(12)))
            .map_err(|e| e.to_string())?;
        serde_json::to_writer(&mut stream, request).map_err(|e| e.to_string())?;
        stream.write_all(b"\n").map_err(|e| e.to_string())?;
        let mut response = String::new();
        BufReader::new(stream)
            .take(AGENT_MESSAGE_MAX)
            .read_to_string(&mut response)
            .map_err(|e| e.to_string())?;
        let result: Value = serde_json::from_str(&response)
            .map_err(|_| "Invalid desktop service response".to_string())?;
        if result.get("available").is_none()
            && let Some(error) = result.get("error").and_then(Value::as_str)
        {
            Err(error.to_owned())
        } else {
            Ok(result)
        }
    }
}

fn accessibility_registry_is_ready(snapshot: &Value) -> bool {
    snapshot["applications"]
        .as_array()
        .is_some_and(|applications| !applications.is_empty())
        && snapshot["nodesVisited"].as_u64().unwrap_or_default() > 0
}

fn scroll_ticks(delta_pixels: f64, remainder: f64) -> Result<(i64, f64), InputError> {
    if !delta_pixels.is_finite() || delta_pixels.abs() > 800.0 {
        return Err(InputError::Invalid(
            "scroll delta must be a finite value between -800 and 800 pixels",
        ));
    }
    let accumulated = delta_pixels / 40.0 + remainder;
    let ticks = accumulated.trunc().clamp(-20.0, 20.0) as i64;
    let next = accumulated - ticks as f64;
    Ok((ticks, next))
}

fn verify_focus_enabled(value: &Value) -> bool {
    value
        .get("verifyFocus")
        .and_then(Value::as_bool)
        .unwrap_or(true)
}

/// Some keyboard input is meant to close a window or move focus (Alt+F4,
/// Ctrl+Q, Ctrl+W). For those chords the post-injection focus cannot prove
/// delivery: the target disappearing is a successful outcome, not evidence
/// that the input landed nowhere. Text and ordinary keys still use the strict
/// focus check because they should never move focus by themselves.
fn keyboard_input_may_move_focus(action: &str, value: &Value) -> bool {
    if action != "key-chord" {
        return false;
    }
    let Some(keys) = value["keys"].as_array() else {
        return false;
    };
    let names = keys
        .iter()
        .filter_map(Value::as_str)
        .map(|key| {
            input::key_name(key)
                .unwrap_or(key)
                .chars()
                .filter(|character| character.is_ascii_alphanumeric())
                .flat_map(char::to_lowercase)
                .collect::<String>()
        })
        .collect::<Vec<_>>();
    let has = |wanted: &str| names.iter().any(|key| key == wanted);
    let target = names.last().map(String::as_str).unwrap_or_default();
    (has("altl") || has("altr")) && target == "f4"
        || (has("controll") || has("controlr")) && matches!(target, "q" | "w")
}

fn require_lease(caller: Lease, owner: Lease) -> Result<(), InputError> {
    if owner == Lease::ReadOnly {
        // A read-only lease keeps observation open and refuses all input.
        return Err(InputError::LeaseConflict("read-only"));
    }
    if caller == owner {
        Ok(())
    } else {
        Err(InputError::LeaseConflict(owner.as_str()))
    }
}

pub fn is_tool(name: &str) -> bool {
    matches!(
        name,
        "desktop_status"
            | "desktop_screenshot"
            | "desktop_input"
            | "desktop_observe"
            | "desktop_act"
            | "desktop_launch_app"
            | "desktop_clipboard"
            | "desktop_windows"
            | "desktop_files"
            | "desktop_wait"
            | "desktop_record"
    )
}

/// Saves the frame for the display path and, when the model accepts images,
/// inlines the pixels in the same format view_image produces, so looking at
/// the screen costs one tool call instead of two. With `display` the frame
/// is also stored as a shared attachment of the agent session in the same
/// call, so it reaches the person's chat without a second display_image
/// round trip.
fn frame_result(
    workspace: &Path,
    value: &Value,
    display: bool,
    session_path: Option<&Path>,
) -> Result<String, String> {
    let saved = save_agent_frame(workspace, value)?;
    let encoded = value["jpeg"].as_str().unwrap_or_default();
    let bytes = base64::engine::general_purpose::STANDARD
        .decode(encoded)
        .unwrap_or_default();
    let mut text = match crate::images::prepare(&bytes, &saved, || false) {
        Ok(prepared) => format!(
            "{}\nAlso saved to `{saved}`.",
            crate::images::display(&prepared)
        ),
        Err(_) => saved.clone(),
    };
    if display {
        match session_path {
            Some(session_path) => {
                match crate::images::share_for_session(
                    &bytes,
                    &saved,
                    &crate::config::data_dir(),
                    session_path,
                ) {
                    Ok(shared) => {
                        text.push_str(&format!("\n{}", crate::images::display_shared(&shared)));
                    }
                    Err(error) => {
                        text.push_str(&format!(
                            "\nThe frame could not be attached to the reply ({error}); pass `{saved}` to display_image instead."
                        ));
                    }
                }
            }
            None => {
                text.push_str(
                    "\nNo session context is available for inline display; pass the saved path to display_image to show it.",
                );
            }
        }
    } else {
        text.push_str(" Pass the saved path to display_image to show it without re-inspecting, or re-capture with display:true.");
    }
    Ok(text)
}

/// Waits briefly for the screen to settle (two identical consecutive frames)
/// so a composite screenshot does not catch half-drawn output, then inlines
/// the frame. Bounded at 2.5 s; a screen that keeps changing returns anyway.
fn settled_frame_result(
    workspace: &Path,
    session_id: &str,
    session_path: Option<&Path>,
) -> Result<String, String> {
    let deadline = std::time::Instant::now() + Duration::from_millis(2500);
    let mut last = Desktop::agent_frame(session_id, &Value::Null)?["jpeg"].clone();
    loop {
        std::thread::sleep(Duration::from_millis(300));
        let frame = Desktop::agent_frame(session_id, &Value::Null)?;
        if frame["jpeg"] == last || std::time::Instant::now() >= deadline {
            return frame_result(workspace, &frame, false, session_path);
        }
        last = frame["jpeg"].clone();
    }
}

pub fn execute_tool(call: &glass_mod_api::ToolCall, workspace: &Path) -> crate::tools::Outcome {
    execute_tool_for_session(call, workspace, None)
}

pub fn execute_tool_for_session(
    call: &glass_mod_api::ToolCall,
    workspace: &Path,
    session_path: Option<&Path>,
) -> crate::tools::Outcome {
    let mut args = match serde_json::from_str::<Value>(&call.arguments) {
        Ok(value) if value.is_object() => value,
        Ok(_) => return crate::tools::Outcome::err("arguments must be a JSON object"),
        Err(error) => {
            return crate::tools::Outcome::err(format!("invalid JSON arguments: {error}"));
        }
    };
    if let Err(error) = crate::secret_placeholders::inject(&call.name, &mut args) {
        return crate::tools::Outcome::err(error);
    }
    let result = match call.name.as_str() {
        "desktop_status" => Desktop::agent_status().map(|value| value.to_string()),
        "desktop_input" if args["action"] == "paste" => {
            paste(&args, workspace).map(|value| value.to_string())
        }
        "desktop_input" => {
            let wants_frame = args
                .as_object_mut()
                .and_then(|object| object.remove("thenScreenshot"))
                .and_then(|value| value.as_bool())
                == Some(true);
            let session = args["sessionId"].as_str().unwrap_or_default().to_owned();
            match Desktop::agent_input(&args) {
                Ok(value) if wants_frame && !session.is_empty() => {
                    let base = value.to_string();
                    match settled_frame_result(workspace, &session, session_path) {
                        Ok(frame) => Ok(format!("{base}\n{frame}")),
                        Err(_) => Ok(base),
                    }
                }
                other => other.map(|value| value.to_string()),
            }
        }
        "desktop_wait" => wait_for_desktop(&args).map(|value| value.to_string()),
        "desktop_record" => Desktop::agent_record(&args).map(|value| value.to_string()),
        "desktop_launch_app" => {
            let wants_frame = args
                .as_object_mut()
                .and_then(|object| object.remove("waitForWindow"))
                .and_then(|value| value.as_bool())
                == Some(true);
            let session = args["sessionId"].as_str().unwrap_or_default().to_owned();
            match Desktop::agent_launch_app(&args) {
                Ok(value) if wants_frame && !session.is_empty() => {
                    let base = value.to_string();
                    match settled_frame_result(workspace, &session, session_path) {
                        Ok(frame) => Ok(format!("{base}\n{frame}")),
                        Err(_) => Ok(base),
                    }
                }
                other => other.map(|value| value.to_string()),
            }
        }
        "desktop_clipboard" => {
            Desktop::agent_clipboard(&args, workspace).map(|value| value.to_string())
        }
        "desktop_windows" => Desktop::agent_windows(&args).map(|value| value.to_string()),
        "desktop_files" => Desktop::agent_files(&args, workspace).map(|value| value.to_string()),
        "desktop_observe" => Desktop::agent_observe(&args).map(|value| value.to_string()),
        "desktop_act" => Desktop::agent_act(&args).map(|value| value.to_string()),
        "desktop_screenshot" => {
            let display = args.get("display").and_then(Value::as_bool) == Some(true);
            let session_id = args
                .get("sessionId")
                .and_then(Value::as_str)
                .ok_or_else(|| "sessionId is required from desktop_status".to_owned());
            session_id.and_then(|session_id| {
                if args.get("labels").is_some_and(|labels| !labels.is_null()) {
                    labelled_screenshot(workspace, session_id, &args)
                } else {
                    Desktop::agent_frame(session_id, &args["region"])
                        .and_then(|value| frame_result(workspace, &value, display, session_path))
                }
            })
        }
        _ => Err("unknown desktop tool".into()),
    };
    match result {
        Ok(body) => crate::tools::Outcome::ok(crate::secret_placeholders::redact(&body)),
        Err(error) => {
            crate::tools::Outcome::err(crate::secret_placeholders::redact(&with_next_step(error)))
        }
    }
}

/// The human's own graphical session type. Managed desktops always run on a
/// private Xvfb X11 display, so a Wayland host only changes what the human
/// sees, never what the agent controls.
fn host_session() -> &'static str {
    let wayland = std::env::var_os("WAYLAND_DISPLAY").is_some_and(|v| !v.is_empty())
        || std::env::var("XDG_SESSION_TYPE").is_ok_and(|v| v == "wayland");
    if wayland {
        "wayland"
    } else if std::env::var_os("DISPLAY").is_some_and(|v| !v.is_empty()) {
        "x11"
    } else {
        "none"
    }
}

/// Appends a concrete recovery step to errors whose text does not already
/// tell the model what to call next.
/// `desktop_input` `paste`: write the clipboard, then press Control+V.
fn paste(args: &Value, workspace: &Path) -> Result<Value, String> {
    let session_id = args["sessionId"]
        .as_str()
        .ok_or("sessionId is required from desktop_status")?;
    let text = args["text"]
        .as_str()
        .filter(|text| !text.is_empty())
        .ok_or("paste needs non-empty text")?;
    Desktop::agent_clipboard(
        &json!({"action":"write","sessionId":session_id,"text":text}),
        workspace,
    )?;
    Desktop::agent_input(
        &json!({"action":"key-chord","sessionId":session_id,"keys":["Control","V"]}),
    )?;
    Ok(json!({"sent":true,"sessionId":session_id,"pastedBytes":text.len()}))
}

/// Whether any `name` in an observation contains `text`, case-insensitive.
fn observation_names_contain(observation: &Value, text: &str) -> bool {
    match observation {
        Value::Object(object) => {
            let visible = object
                .get("states")
                .and_then(Value::as_array)
                .is_some_and(|states| {
                    ["visible", "showing"]
                        .iter()
                        .all(|state| states.iter().any(|value| value == state))
                })
                && object.get("onscreen") != Some(&Value::Bool(false));
            (visible
                && object
                    .get("name")
                    .and_then(Value::as_str)
                    .is_some_and(|name| name.to_lowercase().contains(&text.to_lowercase())))
                || ["nodes", "children"].iter().any(|key| {
                    object
                        .get(*key)
                        .is_some_and(|value| observation_names_contain(value, text))
                })
        }
        Value::Array(items) => items
            .iter()
            .any(|item| observation_names_contain(item, text)),
        _ => false,
    }
}

/// Read the launch outcome the desktop agent recorded in the session
/// itself. The record lives server-side, so every client of the same
/// managed session — however many tool hosts share it — sees the same
/// answer, for the whole lifetime of the session rather than a wall-clock
/// window in one process. When the agent cannot be asked, the wait simply
/// proceeds without the memory.
fn launch_failure_from_status(session_id: &str) -> Option<String> {
    let status = Desktop::agent_status().ok()?;
    launch_error_from_status(&status, session_id)
}

fn launch_error_from_status(status: &Value, session_id: &str) -> Option<String> {
    if status.get("sessionId").and_then(Value::as_str) != Some(session_id) {
        return None;
    }
    status
        .get("lastLaunchError")
        .and_then(Value::as_str)
        .map(str::to_owned)
}

fn wait_for_desktop(args: &Value) -> Result<Value, String> {
    let session_id = args["sessionId"]
        .as_str()
        .ok_or("sessionId is required from desktop_status")?;
    let timeout_ms = args["timeoutMs"]
        .as_u64()
        .unwrap_or(5000)
        .clamp(250, 30_000);
    if let Some(failure) = launch_failure_from_status(session_id) {
        return Err(format!(
            "The application launch already failed, so there is nothing to wait for: {failure}"
        ));
    }
    let started = std::time::Instant::now();
    let deadline = started + Duration::from_millis(timeout_ms);
    let waited = || started.elapsed().as_millis() as u64;
    match args["until"].as_str() {
        Some("change") => {
            let first = Desktop::agent_frame(session_id, &Value::Null)?["jpeg"].clone();
            loop {
                std::thread::sleep(Duration::from_millis(250));
                let frame = Desktop::agent_frame(session_id, &Value::Null)?;
                if frame["jpeg"] != first {
                    return Ok(json!({"changed":true,"waitedMs":waited(),"sessionId":session_id}));
                }
                if std::time::Instant::now() >= deadline {
                    return Err(format!(
                        "The screen did not change within {timeout_ms} ms.\nNext: call desktop_screenshot to see the current state; the action may have failed or need a longer timeoutMs."
                    ));
                }
            }
        }
        Some("text") => {
            let text = args["text"]
                .as_str()
                .map(str::trim)
                .filter(|text| !text.is_empty() && text.len() <= 120)
                .ok_or("until=text needs text of 1-120 bytes")?;
            loop {
                let observation = Desktop::agent_observe(
                    &json!({"sessionId":session_id,"query":format!("name:{text}")}),
                )?;
                if observation_names_contain(&observation, text) {
                    return Ok(
                        json!({"found":true,"text":text,"waitedMs":waited(),"sessionId":session_id}),
                    );
                }
                if std::time::Instant::now() >= deadline {
                    return Err(format!(
                        "No visible element named like \"{text}\" appeared within {timeout_ms} ms.\nNext: call desktop_screenshot to see the screen; try a shorter phrase, or until=\"change\" for text that is not exposed to accessibility."
                    ));
                }
                std::thread::sleep(Duration::from_millis(500));
            }
        }
        other => Err(format!(
            "desktop_wait until must be change or text.{}{}",
            other
                .map(|attempted| format!(" Got \"{attempted}\"."))
                .unwrap_or_default(),
            crate::tools::did_you_mean(other.unwrap_or_default(), &["change", "text"])
        )),
    }
}

fn with_next_step(error: String) -> String {
    let lower = error.to_ascii_lowercase();
    if lower.contains("call desktop_") || lower.contains("install") {
        return error;
    }
    let next = if lower.contains("desktop service is unavailable")
        || lower.contains("no managed desktop session")
    {
        "the managed desktop is unavailable or still starting. Call desktop_status again; for web pages use the browser_* tools instead."
    } else if lower.contains("held by the other participant") {
        "the human has desktop control. Wait, then call desktop_status until lease is \"agent\" before sending input."
    } else if lower.contains("read-only") {
        "input is disabled in read-only mode; use desktop_observe or desktop_screenshot to report what you see."
    } else if lower.contains("sessionid") {
        "call desktop_status and pass its current sessionId."
    } else if lower.contains("frame") && lower.contains("stale") {
        "the capture is not producing frames; call desktop_status, and use desktop_observe, which does not need frames."
    } else {
        return error;
    };
    format!("{error}\nNext: {next}")
}

/// Observes the controls matching `labels.query`, draws a numbered box on
/// each onscreen one and lists what each number is, so the image and the
/// accessibility targets line up.
fn labelled_screenshot(workspace: &Path, session_id: &str, args: &Value) -> Result<String, String> {
    if !args["region"].is_null() {
        return Err("desktop_screenshot takes either region or labels, not both; zoom with region after reading the labels".into());
    }
    let labels = args["labels"]
        .as_object()
        .ok_or("labels must be an object such as {\"query\":\"Save\"}")?;
    if labels
        .keys()
        .any(|key| !matches!(key.as_str(), "query" | "windowId"))
    {
        return Err("labels accepts only query and windowId".into());
    }
    let query = labels
        .get("query")
        .and_then(Value::as_str)
        .filter(|query| !query.trim().is_empty())
        .ok_or("labels.query is required: name the app, window or controls to label, as in desktop_observe")?;
    let mut observe = json!({"sessionId": session_id, "query": query});
    if let Some(window_id) = labels.get("windowId") {
        observe["windowId"] = window_id.clone();
    }
    let observation =
        Desktop::agent_request(&json!({"action":"observe","value":observe,"labelScan":true}))?;
    let matches: Vec<Value> = observation["nodes"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|node| node["bounds"].is_object())
        .cloned()
        .collect();
    let stack = label_window_stack(
        Desktop::agent_request(&json!({"action":"window_stack","sessionId":session_id})),
        !matches.is_empty(),
    )?;
    let stack = stack["windows"].as_array().map(Vec::as_slice);
    let LabelSelection {
        nodes,
        hidden,
        unknown,
    } = uncovered_labels(
        matches,
        stack,
        observation["labelWindows"].as_array().map(Vec::as_slice),
    );
    if nodes.is_empty() {
        let reason = if unknown > 0 {
            "occlusion is unknown because window ownership or stacking could not be established; those labels were omitted"
        } else if hidden > 0 {
            "every match is covered or its window is not visible on this workspace"
        } else {
            "no onscreen control matched"
        };
        return Err(format!(
            "Nothing was labelled for the query {query:?}: {reason}. Next: bring the window forward with desktop_windows, broaden the query, scope it with a windowId from desktop_observe, or call desktop_screenshot without labels."
        ));
    }
    let boxes: Vec<&Value> = nodes.iter().map(|node| &node["bounds"]).collect();
    let frame = Desktop::agent_request(
        &json!({"action":"frame","sessionId":session_id,"region":null,"labels":boxes}),
    )?;
    if let Some(error) = frame["error"].as_str() {
        return Err(error.to_owned());
    }
    let saved = save_agent_frame(workspace, &frame)?;
    let legend = label_legend(&observation, &nodes, hidden, unknown);
    Ok(format!("{saved}\n{legend}"))
}

fn label_window_stack(stack: Result<Value, String>, has_matches: bool) -> Result<Value, String> {
    match stack {
        Ok(stack) => Ok(stack),
        Err(error) if has_matches => Err(format!(
            "Cannot label controls because X11 stacking is unavailable: {error}. No number boxes were drawn; call desktop_screenshot without labels."
        )),
        Err(_) => Ok(Value::Null),
    }
}

/// Whether a window from `window_stack` covers a screen-fraction point.
fn window_covers(window: &Value, x: f64, y: f64) -> bool {
    let (Some(left), Some(top), Some(width), Some(height)) = (
        window["x"].as_f64(),
        window["y"].as_f64(),
        window["width"].as_f64(),
        window["height"].as_f64(),
    ) else {
        return false;
    };
    x >= left && x < left + width && y >= top && y < top + height
}

/// Drops matches whose control is fully covered by windows stacked above its
/// own window, and the pointer of a match whose click point is covered.
/// AT-SPI reports such controls as showing, so only X11 stacking reveals it.
fn uncovered_labels(
    nodes: Vec<Value>,
    stack: Option<&[Value]>,
    windows: Option<&[Value]>,
) -> LabelSelection {
    let mut selection = LabelSelection {
        nodes: Vec::new(),
        hidden: 0,
        unknown: 0,
    };
    let (Some(stack), Some(windows)) = (stack, windows) else {
        selection.unknown = nodes.len();
        return selection;
    };
    selection.nodes = nodes
        .into_iter()
        .filter_map(|mut node| {
            let bounds = LabelRect::from_value(&node["bounds"])?;
            let Some(owner) = label_window_owner(&node["owningWindow"], windows, stack) else {
                selection.unknown += 1;
                return None;
            };
            if stack[owner]["visible"] != true {
                selection.hidden += 1;
                return None;
            }
            let surface = label_popup_surface(&node, bounds, owner, stack).unwrap_or(owner);
            let covered = |px: f64, py: f64| {
                stack[surface + 1..]
                    .iter()
                    .any(|window| window["visible"] == true && window_covers(window, px, py))
            };
            let mut visible = vec![bounds];
            for window in stack[surface + 1..]
                .iter()
                .filter(|window| window["visible"] == true)
            {
                let Some(occluder) = LabelRect::from_value(window) else {
                    continue;
                };
                visible = visible
                    .into_iter()
                    .flat_map(|rect| rect.subtract(occluder))
                    .collect();
                if visible.is_empty() {
                    break;
                }
            }
            let visible_pixels = visible
                .iter()
                .map(|rect| {
                    (rect.right - rect.left)
                        * WIDTH as f64
                        * (rect.bottom - rect.top)
                        * HEIGHT as f64
                })
                .sum::<f64>();
            if visible_pixels < 1.0 {
                selection.hidden += 1;
                return None;
            }
            if let (Some(px), Some(py)) = (
                node["pointerTarget"]["x"].as_f64(),
                node["pointerTarget"]["y"].as_f64(),
            ) && covered(px, py)
            {
                node["pointerTarget"] = Value::Null;
            }
            Some(node)
        })
        .collect();
    selection.nodes.truncate(capture::MAX_LABELS);
    selection
}

struct LabelSelection {
    nodes: Vec<Value>,
    hidden: usize,
    unknown: usize,
}

#[derive(Clone, Copy, Debug, PartialEq)]
struct LabelRect {
    left: f64,
    top: f64,
    right: f64,
    bottom: f64,
}

impl LabelRect {
    fn from_value(value: &Value) -> Option<Self> {
        let left = value["x"].as_f64()?;
        let top = value["y"].as_f64()?;
        let right = left + value["width"].as_f64()?;
        let bottom = top + value["height"].as_f64()?;
        (left.is_finite()
            && top.is_finite()
            && right.is_finite()
            && bottom.is_finite()
            && right > left
            && bottom > top)
            .then_some(Self {
                left,
                top,
                right,
                bottom,
            })
    }

    fn subtract(self, other: Self) -> Vec<Self> {
        let left = self.left.max(other.left);
        let top = self.top.max(other.top);
        let right = self.right.min(other.right);
        let bottom = self.bottom.min(other.bottom);
        if left >= right || top >= bottom {
            return vec![self];
        }
        [
            Self {
                bottom: top,
                ..self
            },
            Self {
                top: bottom,
                ..self
            },
            Self {
                left: self.left,
                top,
                right: left,
                bottom,
            },
            Self {
                left: right,
                top,
                right: self.right,
                bottom,
            },
        ]
        .into_iter()
        .filter(|rect| rect.right > rect.left && rect.bottom > rect.top)
        .collect()
    }
}

fn rectangles_overlap(a: &Value, b: &Value) -> bool {
    let rect = |value: &Value| {
        Some((
            value["x"].as_f64()?,
            value["y"].as_f64()?,
            value["width"].as_f64()?,
            value["height"].as_f64()?,
        ))
    };
    let (Some((ax, ay, aw, ah)), Some((bx, by, bw, bh))) = (rect(a), rect(b)) else {
        return false;
    };
    aw > 0.0
        && ah > 0.0
        && bw > 0.0
        && bh > 0.0
        && ax < bx + bw
        && bx < ax + aw
        && ay < by + bh
        && by < ay + ah
}

fn label_window_owner(owner: &Value, windows: &[Value], stack: &[Value]) -> Option<usize> {
    let id = owner["windowId"].as_str()?;
    let window = windows.iter().find(|window| window["windowId"] == id)?;
    let pid = window["pid"].as_u64().filter(|pid| *pid > 0)?;
    let clients = stack
        .iter()
        .enumerate()
        .filter(|(_, client)| client["occluderOnly"] != true && client["pid"].as_u64() == Some(pid))
        .collect::<Vec<_>>();
    let peers = windows
        .iter()
        .filter(|window| window["pid"].as_u64() == Some(pid))
        .collect::<Vec<_>>();
    if clients.len() == 1 && peers.len() == 1 {
        return Some(clients[0].0);
    }
    let same_window = |a: &Value, b: &Value| {
        a["title"].as_str().is_some() && a["title"] == b["title"] && rectangles_overlap(a, b)
    };
    let candidates = clients
        .into_iter()
        .filter(|(_, client)| same_window(window, client))
        .collect::<Vec<_>>();
    let [(index, client)] = candidates.as_slice() else {
        return None;
    };
    (peers
        .into_iter()
        .filter(|peer| same_window(peer, client))
        .count()
        == 1)
        .then_some(*index)
}

fn label_popup_surface(
    node: &Value,
    bounds: LabelRect,
    owner: usize,
    stack: &[Value],
) -> Option<usize> {
    let role = node["role"].as_str()?;
    if node["inPopupMenu"] != true
        || !["menu item", "check menu item", "radio menu item"]
            .iter()
            .any(|menu_role| role.eq_ignore_ascii_case(menu_role))
    {
        return None;
    }
    let pid = stack[owner]["pid"].as_u64().filter(|pid| *pid > 0)?;
    let mut candidates = stack
        .iter()
        .enumerate()
        .skip(owner + 1)
        .filter_map(|(index, window)| {
            if window["occluderOnly"] != true
                || window["visible"] != true
                || window["pid"].as_u64() != Some(pid)
            {
                return None;
            }
            let popup = LabelRect::from_value(window)?;
            let origin_error = 0.5 / accessibility::BOUNDS_ROUNDING_SCALE + f64::EPSILON;
            let edge_error = 1.0 / accessibility::BOUNDS_ROUNDING_SCALE + f64::EPSILON;
            (popup.left <= bounds.left + origin_error
                && popup.top <= bounds.top + origin_error
                && popup.right + edge_error >= bounds.right
                && popup.bottom + edge_error >= bounds.bottom)
                .then_some(index)
        });
    let surface = candidates.next()?;
    candidates.next().is_none().then_some(surface)
}

fn label_legend(observation: &Value, nodes: &[Value], hidden: usize, unknown: usize) -> String {
    let revision = &observation["revision"];
    let actionable = observation["queryAmbiguous"] != true && observation["truncated"] != true;
    let mut legend = format!(
        "Numbered boxes mark {} matching control(s) from desktop_observe revision {revision}. Act on a number with desktop_act using its targetId, this revision and the sessionId; a number with only a pointer is clicked with desktop_input pointer-click at that x/y.",
        nodes.len()
    );
    if !actionable {
        legend.push_str(" The match is ambiguous or truncated, so no number can be acted on yet: refine labels.query or pass a windowId, then label again.");
    }
    if hidden > 0 {
        legend.push_str(&format!(" {hidden} more match(es) are covered by other windows or not visible on this workspace and were not labelled; bring their window forward with desktop_windows to see them."));
    }
    if unknown > 0 {
        legend.push_str(&format!(" Occlusion is unknown for {unknown} match(es): window ownership or stacking could not be established, so their labels were omitted."));
    }
    for (index, node) in nodes.iter().enumerate() {
        let mut line = format!(
            "\n[{}] {} {:?}",
            index + 1,
            node["role"].as_str().unwrap_or("control"),
            node["name"].as_str().unwrap_or("")
        );
        if let Some(target_id) = node["targetId"].as_str() {
            line.push_str(&format!(" targetId={target_id}"));
        }
        if let (Some(x), Some(y)) = (
            node["pointerTarget"]["x"].as_f64(),
            node["pointerTarget"]["y"].as_f64(),
        ) {
            line.push_str(&format!(" pointer x={x:.4} y={y:.4}"));
        }
        if node["targetId"].is_null() && node["pointerTarget"].is_null() {
            line.push_str(" (look only)");
        }
        legend.push_str(&line);
    }
    legend
}

fn save_agent_frame(workspace: &Path, value: &Value) -> Result<String, String> {
    let encoded = value["jpeg"]
        .as_str()
        .ok_or("Desktop service returned no screenshot")?;
    let bytes = base64::engine::general_purpose::STANDARD
        .decode(encoded)
        .map_err(|_| "Desktop service returned an invalid screenshot")?;
    if bytes.len() > MAX_FRAME
        || !bytes.starts_with(&[0xff, 0xd8])
        || !bytes.ends_with(&[0xff, 0xd9])
    {
        return Err("Desktop screenshot is invalid or exceeds its size limit".into());
    }
    let root = workspace
        .canonicalize()
        .map_err(|e| format!("Workspace unavailable: {e}"))?;
    let desktop_root = value["workspaceRoot"]
        .as_str()
        .map(Path::new)
        .ok_or("Connect desktop did not report its workspace")?
        .canonicalize()
        .map_err(|e| format!("Connect desktop workspace is unavailable: {e}"))?;
    if !root.starts_with(&desktop_root) {
        return Err("This GC thread and the Connect desktop use unrelated workspace roots; screenshot not saved".into());
    }
    let artifacts = root.join(".gc-artifacts");
    create_private_directory(&artifacts)?;
    let directory = artifacts.join("desktop");
    create_private_directory(&directory)?;
    let session_id = value["sessionId"].as_str().unwrap_or("session");
    let seq = value["seq"]
        .as_u64()
        .ok_or("Desktop service returned no frame sequence")?;
    let filename = format!(
        "desktop-{}-{seq}-{}.jpg",
        session_id
            .chars()
            .filter(|c| c.is_ascii_hexdigit())
            .take(48)
            .collect::<String>(),
        random_accessibility_revision()?
    );
    let path = directory.join(&filename);
    let mut file = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .custom_flags(libc::O_NOFOLLOW)
        .open(&path)
        .map_err(|e| format!("Could not save desktop screenshot: {e}"))?;
    file.write_all(&bytes)
        .map_err(|e| format!("Could not save desktop screenshot: {e}"))?;
    file.sync_all()
        .map_err(|e| format!("Could not save desktop screenshot: {e}"))?;
    prune_agent_frames(&directory, &format!("desktop-{session_id}-"), &path);
    let zoom = match (
        value["region"]["x"].as_f64(),
        value["region"]["y"].as_f64(),
        value["region"]["width"].as_f64(),
        value["region"]["height"].as_f64(),
        value["imageWidth"].as_u64(),
        value["imageHeight"].as_u64(),
    ) {
        (Some(x), Some(y), Some(w), Some(h), Some(iw), Some(ih)) => format!(
            " It is a {iw}x{ih} zoom of region x={x}, y={y}, width={w}, height={h}: a pixel (px, py) in it maps to desktop_input x = {x} + px / {iw} * {w}, y = {y} + py / {ih} * {h}."
        ),
        _ => String::new(),
    };
    Ok(format!(
        "Fresh desktop frame {seq} saved to `.gc-artifacts/desktop/{filename}`.{zoom} Use `view_image` with that relative path to inspect its pixels."
    ))
}

fn prune_agent_frames(directory: &Path, prefix: &str, keep: &Path) {
    let Ok(entries) = std::fs::read_dir(directory) else {
        return;
    };
    let mut frames = entries
        .flatten()
        .filter_map(|entry| {
            let name = entry.file_name();
            let path = entry.path();
            if !name.to_string_lossy().starts_with(prefix)
                || entry.file_type().ok()?.is_symlink()
                || !entry.file_type().ok()?.is_file()
            {
                return None;
            }
            let modified = entry.metadata().ok()?.modified().ok()?;
            Some((path, modified))
        })
        .collect::<Vec<_>>();
    if frames.len() <= 8 {
        return;
    }
    frames.sort_by_key(|(_, modified)| *modified);
    let remove_count = frames.len().saturating_sub(8);
    for (path, _) in frames.into_iter().take(remove_count) {
        if path != keep {
            let _ = std::fs::remove_file(path);
        }
    }
}

fn create_private_directory(path: &Path) -> Result<(), String> {
    let created = match std::fs::symlink_metadata(path) {
        Ok(meta) if meta.file_type().is_dir() => false,
        Ok(_) => return Err("Desktop artifact path is not a directory".into()),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            std::fs::create_dir(path)
                .map_err(|e| format!("Could not create desktop artifact directory: {e}"))?;
            true
        }
        Err(error) => {
            return Err(format!(
                "Could not inspect desktop artifact directory: {error}"
            ));
        }
    };
    if created {
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o700))
            .map_err(|e| format!("Could not secure desktop artifact directory: {e}"))?;
    }
    Ok(())
}

#[derive(Debug)]
pub enum InputError {
    Invalid(&'static str),
    Unavailable,
    NoSession,
    LeaseConflict(&'static str),
    Display(String),
}

impl InputError {
    pub fn message(&self) -> &str {
        match self {
            Self::Invalid(message) => message,
            Self::Unavailable => "Desktop state unavailable",
            Self::NoSession => "No managed desktop session is running",
            Self::LeaseConflict(lease) => {
                if *lease == "read-only" {
                    "Desktop input lease is read-only; observation remains available"
                } else {
                    "Desktop input lease is held by the other participant"
                }
            }
            Self::Display(message) => message,
        }
    }

    pub fn lease(&self) -> Option<&'static str> {
        match self {
            Self::LeaseConflict(lease) => Some(lease),
            _ => None,
        }
    }
}

fn handle_agent_request(mut stream: UnixStream, desktop: Arc<Desktop>) -> Result<(), String> {
    stream
        .set_read_timeout(Some(Duration::from_secs(12)))
        .map_err(|e| e.to_string())?;
    stream
        .set_write_timeout(Some(Duration::from_secs(12)))
        .map_err(|e| e.to_string())?;
    let mut line = String::new();
    BufReader::new(stream.try_clone().map_err(|e| e.to_string())?)
        // Owner clipboard writes are bounded separately at 64 KiB before JSON
        // encoding; keep the private socket cap above that bounded form while
        // still preventing an unbounded line allocation.
        .take(256 * 1024)
        .read_line(&mut line)
        .map_err(|e| e.to_string())?;
    let request: Value = serde_json::from_str(&line).map_err(|e| e.to_string())?;
    let result = match request["action"].as_str() {
        Some("input") => match request["value"]["sessionId"].as_str() {
            Some(session_id) => desktop
                .input_for_session(Lease::Agent, Some(session_id), &request["value"])
                .map_err(|error| error.message().to_owned()),
            None => Err("sessionId is required from desktop_status".into()),
        },
        Some("owner-input") => match request["value"]["sessionId"].as_str() {
            Some(session_id) => desktop
                .owner_input_for_session(Some(session_id), &request["value"])
                .map_err(|error| error.message().to_owned()),
            None => Err("sessionId is required from desktop_status".into()),
        },
        Some("release-input") => match request["value"]["sessionId"].as_str() {
            Some(session_id) => desktop.release_input_for_session(session_id),
            None => Err("sessionId is required before releasing desktop input".into()),
        },
        Some("input-focus") => match request["value"]["sessionId"].as_str() {
            Some(session_id) => desktop.input_focus_for_session(session_id),
            None => Err("sessionId is required before reading desktop input focus".into()),
        },
        Some("status") => {
            let mut status = desktop.status();
            if let Some(object) = status.as_object_mut() {
                object.insert("agentPid".into(), json!(std::process::id()));
                object.insert("agentProtocol".into(), json!(3));
                object.insert("agentVersion".into(), json!(env!("CARGO_PKG_VERSION")));
            }
            Ok(status)
        }
        Some("start") => desktop.start(),
        Some("start_selected") => match (
            request["environment"].as_str(),
            request["lifecycle"].as_str(),
        ) {
            (Some(environment), Some(lifecycle)) => desktop.start_selected(environment, lifecycle),
            _ => Err("Choose both desktop environment and lifecycle".into()),
        },
        Some("stop") => match request["sessionId"].as_str() {
            Some(id) => desktop.stop_scoped(Some(id)),
            None => Err("sessionId is required before stopping a desktop".into()),
        },
        Some("observe") => match request["value"]["sessionId"].as_str() {
            Some(session_id) => desktop.observe_accessibility_for(
                Some(session_id),
                request["value"]["query"].as_str(),
                request["value"]["windowId"].as_str(),
                request["labelScan"] == true,
            ),
            None => Err("sessionId is required from desktop_status".into()),
        },
        Some("act") => desktop.act_accessibility(&request["value"]),
        Some("launch_app") => desktop.launch_app(&request["value"]),
        Some("clipboard") => request["workspace"]
            .as_str()
            .ok_or_else(|| "trusted thread workspace is required".to_owned())
            .and_then(|workspace| desktop.clipboard(&request["value"], Path::new(workspace))),
        Some("owner-clipboard") => desktop.owner_clipboard_write(&request["value"]),
        Some("windows") => desktop.windows(&request["value"]),
        Some("files") => request["workspace"]
            .as_str()
            .ok_or_else(|| "trusted thread workspace is required".to_owned())
            .and_then(|workspace| desktop.files(&request["value"], Path::new(workspace))),
        Some("window_stack") => match request["sessionId"].as_str() {
            Some(session_id) => desktop.window_stack(session_id),
            None => Err("sessionId is required from desktop_status".into()),
        },
        Some("record") => desktop.record(&request["value"]),
        Some("video-frame") => match request["value"]["sessionId"].as_str() {
            Some(session_id) => {
                let bitrate = video::clamp_bitrate(request["value"]["bitrate"].as_u64());
                desktop
                    .video_frame_after_for_session(
                        Some(session_id),
                        request["value"]["after"].as_u64().unwrap_or(0),
                        Duration::from_millis(
                            request["value"]["timeoutMs"]
                                .as_u64()
                                .unwrap_or(250)
                                .clamp(1, 1_000),
                        ),
                        request["value"]["content"].as_u64(),
                        bitrate,
                        request["value"]["forceKeyframe"].as_bool() == Some(true),
                    )
                    .map(|frame| {
                        frame.unwrap_or_else(|| json!({"timeout":true,"sessionId":session_id}))
                    })
            }
            None => Err("sessionId is required from desktop_status".into()),
        },
        Some("frame") => match request["sessionId"].as_str() {
            Some(session_id) => (|| -> Result<Value, String> {
                let skip_content = request["content"].as_u64();
                let after = request["after"].as_u64().unwrap_or(0);
                let timeout = Duration::from_millis(
                    request["timeoutMs"]
                        .as_u64()
                        .unwrap_or(2_000)
                        .clamp(1, 2_000),
                );
                let frame = if let Some(skip_content) = skip_content {
                    desktop.frame_after_unless_content_for_session(
                        Some(session_id),
                        after,
                        timeout,
                        skip_content,
                    )?
                } else {
                    desktop.frame_after_for_session(Some(session_id), after, timeout)?
                };
                match frame {
                    Some((session_id, workspace_root, seq, captured, frame)) => {
                        let mut value = if !request["labels"].is_null() {
                            capture::labelled(&frame.rgb, &request["labels"])?
                        } else if request["region"].is_null() {
                            json!({"jpeg":base64::engine::general_purpose::STANDARD.encode(frame.jpeg()?)})
                        } else {
                            capture::zoom(&frame.rgb, &request["region"])?
                        };
                        value["sessionId"] = json!(session_id);
                        value["workspaceRoot"] = json!(workspace_root);
                        value["seq"] = json!(seq);
                        value["content"] = json!(frame.content);
                        value["capturedAtMs"] = json!(captured);
                        Ok(value)
                    }
                    None if skip_content.is_some() => {
                        Ok(json!({"timeout":true,"sessionId":session_id}))
                    }
                    None => {
                        Ok(json!({"error":"Desktop frame source did not produce a fresh frame"}))
                    }
                }
            })(),
            None => Err("sessionId is required from desktop_status".into()),
        },
        _ => Err("Unsupported desktop agent operation".to_owned()),
    };
    let response = match result {
        Ok(value) => value,
        Err(error) => json!({"error":error}),
    };
    serde_json::to_writer(&mut stream, &response).map_err(|e| e.to_string())?;
    stream.write_all(b"\n").map_err(|e| e.to_string())
}

#[cfg(test)]
mod tests {
    #[test]
    fn desktop_errors_name_the_next_call() {
        let next = |error: &str| super::with_next_step(error.to_owned());
        assert!(next("Connect desktop service is unavailable: refused").contains("desktop_status"));
        assert!(
            next("Desktop input lease is held by the other participant")
                .contains("lease is \"agent\"")
        );
        assert!(
            next("sessionId is required from desktop_status").contains("Next: call desktop_status")
        );
        let already = "Accessibility target is stale; call desktop_observe again";
        assert_eq!(next(already), already);
        assert_eq!(next("unexpected failure"), "unexpected failure");
    }

    use super::*;
    use std::{
        collections::BTreeMap,
        process::{Command, Stdio},
        sync::atomic::{AtomicUsize, Ordering},
        thread,
    };

    const MAX_BROWSER_ACCEPTANCE_ROUTES: usize = 64;
    const MAX_BROWSER_ACCEPTANCE_VALUES: usize = 32;
    const MAX_BROWSER_ACCEPTANCE_TRACE_BYTES: usize = 64 * 1024;
    const BROWSER_MODEL_MAX_ROUNDS: usize = 64;

    #[derive(Default)]
    struct BrowserAcceptanceTrace {
        tool_calls: usize,
        routes: Vec<String>,
        observations: usize,
        errors: usize,
        error_categories: BTreeMap<String, usize>,
        browser_seen: bool,
        home_seen: bool,
        ownership_seen: bool,
        references_seen: bool,
        slices_seen: bool,
        slice_page_seen: bool,
        two_tab_navigation_seen: bool,
        url_values: Vec<String>,
        page_sequence: Vec<(String, String)>,
        window_names: Vec<String>,
        known_deep_link_text_attempted: bool,
        second_tab_open_requested: bool,
        second_tab_switch_requested: bool,
        second_tab_address_seen: bool,
        first_tab_switch_requested: bool,
        last_browser_address: Option<String>,
    }

    impl BrowserAcceptanceTrace {
        fn record_route(&mut self, route: String) {
            self.tool_calls = self.tool_calls.saturating_add(1);
            if self.routes.len() < MAX_BROWSER_ACCEPTANCE_ROUTES {
                self.routes.push(route);
            }
        }

        fn record_tool_error(&mut self, tool_name: &str, error: &str) {
            self.errors = self.errors.saturating_add(1);
            let tool_name = match tool_name {
                "desktop_observe" | "desktop_act" | "desktop_input" | "desktop_launch_app" => {
                    tool_name
                }
                _ => "unknown_tool",
            };
            let category = format!(
                "{tool_name}:{}",
                desktop_tool_error_category(tool_name, error)
            );
            let count = self.error_categories.entry(category).or_default();
            *count = count.saturating_add(1);
        }

        fn record_tab_navigation_chord(
            &mut self,
            keys: &[String],
            last_verified_url: Option<&str>,
        ) {
            match keys {
                [control, enter]
                    if control == "Control"
                        && enter == "Enter"
                        && last_verified_url.is_some_and(|url| {
                            url.contains("ch04-02-references-and-borrowing.html")
                        }) =>
                {
                    self.second_tab_open_requested = true;
                    self.second_tab_switch_requested = false;
                    self.second_tab_address_seen = false;
                    self.first_tab_switch_requested = false;
                    self.two_tab_navigation_seen = false;
                }
                [control, tab]
                    if control == "Control" && tab == "Tab" && self.second_tab_open_requested =>
                {
                    self.second_tab_switch_requested = true;
                }
                [control, shift, tab]
                    if control == "Control"
                        && shift == "Shift"
                        && tab == "Tab"
                        && self.second_tab_address_seen =>
                {
                    self.first_tab_switch_requested = true;
                }
                _ => {}
            }
        }

        fn record_tab_address(&mut self, url: &str) {
            self.last_browser_address = Some(url.to_owned());
            if self.second_tab_switch_requested && url.contains("ch04-03-slices.html") {
                self.second_tab_address_seen = true;
            }
            if self.first_tab_switch_requested
                && url.contains("ch04-02-references-and-borrowing.html")
            {
                self.two_tab_navigation_seen = true;
            }
        }

        fn invalidate_browser_address(&mut self) {
            self.last_browser_address = None;
        }

        fn record_unique(values: &mut Vec<String>, value: String) {
            if values.len() < MAX_BROWSER_ACCEPTANCE_VALUES && !values.contains(&value) {
                values.push(value);
            }
        }

        fn report(&self, outcome: &str, accepted: bool, elapsed_ms: u128) -> Value {
            json!({
                "outcome": outcome,
                "acceptanceComplete": accepted,
                "elapsedMs": elapsed_ms,
                "provider": "openai",
                "model": "kilo-auto/free",
                "endpointHost": "127.0.0.1",
                "endpointPort": 20128,
                "roundLimit": BROWSER_MODEL_MAX_ROUNDS,
                "toolCalls": self.tool_calls,
                "routesTruncated": self.tool_calls > self.routes.len(),
                "observations": self.observations,
                "toolErrors": self.errors,
                "toolErrorCategories": self.error_categories,
                "routes": self.routes,
                "windowNames": self.window_names,
                "observedUrls": self.url_values,
                "pageSequence": self.page_sequence.iter().map(|(window_title, url)| json!({
                    "windowTitle": window_title,
                    "url": url
                })).collect::<Vec<_>>(),
                "browserSeen": self.browser_seen,
                "homeSeen": self.home_seen,
                "ownershipSeen": self.ownership_seen,
                "referencesSeen": self.references_seen,
                "slicesSeen": self.slices_seen,
                "slicePageSeen": self.slice_page_seen,
                "twoTabNavigationVerified": self.two_tab_navigation_seen
                ,"knownDeepLinkTextAttempted": self.known_deep_link_text_attempted
            })
        }
    }

    fn provider_error_category(error: &crate::provider::Error) -> &'static str {
        match error {
            crate::provider::Error::Status(429, _) => "provider_rate_limited",
            crate::provider::Error::Status(401 | 403, _) => "provider_auth_rejected",
            crate::provider::Error::Status(500..=599, _) => "provider_server_error",
            crate::provider::Error::Status(_, _) => "provider_http_error",
            crate::provider::Error::Transport(_) => "provider_transport_error",
            crate::provider::Error::Config(_) => "provider_configuration_error",
        }
    }

    fn desktop_tool_error_category(tool_name: &str, error: &str) -> &'static str {
        let error = error
            .chars()
            .take(512)
            .collect::<String>()
            .to_ascii_lowercase();
        if error.contains("query must contain") {
            "invalid_query"
        } else if error.contains("observation exceeded") {
            "observation_timeout"
        } else if error.contains("lease") || error.contains("session changed") {
            "session_or_lease_rejected"
        } else if error.contains("stale") || error.contains("revision") {
            "stale_observation"
        } else if error.contains("ambiguous")
            || error.contains("exactly one")
            || error.contains("two targets")
            || error.contains("multiple targets")
        {
            "ambiguous_match"
        } else if error.contains("truncated") || error.contains("incomplete") {
            "incomplete_observation"
        } else if error.contains("unsupported accessibility action")
            || error.contains("not support this action")
            || error.contains("unsupported action")
            || error.contains("no recognized accessibility click action")
        {
            "unsupported_action"
        } else if error.contains("offscreen")
            || error.contains("onscreen")
            || error.contains("no target")
            || error.contains("targetid")
        {
            "target_not_actionable"
        } else if tool_name == "desktop_launch_app" {
            "launch_rejected"
        } else if tool_name == "desktop_input" {
            "input_rejected"
        } else {
            "tool_error"
        }
    }

    fn safe_rust_book_url(value: &str) -> Option<String> {
        let value = if value.starts_with("doc.rust-lang.org/") {
            format!("https://{value}")
        } else {
            value.to_owned()
        };
        let mut url = url::Url::parse(&value).ok()?;
        if url.scheme() != "https"
            || url.host_str() != Some("doc.rust-lang.org")
            || !url.username().is_empty()
            || url.password().is_some()
            || !(matches!(url.path(), "/book" | "/book/") && url.fragment().is_none()
                || (url.path() == "/book/ch04-00-understanding-ownership.html"
                    && url.fragment().is_none())
                || (url.path() == "/book/ch04-02-references-and-borrowing.html"
                    && matches!(url.fragment(), None | Some("references-and-borrowing")))
                || (url.path() == "/book/ch04-03-slices.html"
                    && matches!(url.fragment(), None | Some("string-slices"))))
        {
            return None;
        }
        url.set_query(None);
        if url.as_str().len() > 512 {
            return None;
        }
        Some(url.to_string())
    }

    fn persist_browser_acceptance_trace(report: &Value) -> Result<PathBuf, &'static str> {
        let bytes = serde_json::to_vec(report).map_err(|_| "serialize_failed")?;
        if bytes.len() > MAX_BROWSER_ACCEPTANCE_TRACE_BYTES {
            return Err("trace_too_large");
        }
        let nonce = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_err(|_| "clock_unavailable")?
            .as_nanos();
        let path = std::env::temp_dir().join(format!(
            "glass-browser-acceptance-{}-{nonce}.json",
            std::process::id()
        ));
        let mut options = std::fs::OpenOptions::new();
        options
            .write(true)
            .create_new(true)
            .mode(0o600)
            .custom_flags(libc::O_NOFOLLOW | libc::O_CLOEXEC);
        let mut file = options.open(&path).map_err(|_| "create_failed")?;
        if file.write_all(&bytes).is_err() {
            drop(file);
            let _ = std::fs::remove_file(&path);
            return Err("write_failed");
        }
        Ok(path)
    }

    fn safe_browser_trace_title(value: &str) -> Option<&'static str> {
        let value = value.to_ascii_lowercase();
        if value.contains("understanding ownership") {
            Some("Understanding Ownership")
        } else if value.contains("references and borrowing") {
            Some("References and Borrowing")
        } else if value.contains("the slice type") {
            Some("The Slice Type")
        } else if value.contains("the rust programming language") {
            Some("The Rust Programming Language")
        } else {
            None
        }
    }

    #[test]
    fn desktop_wait_matches_names_not_queries() {
        assert!(super::is_tool("desktop_wait"));
        assert!(super::is_tool("desktop_record"));
        let observation = json!({"query":"saved","nodes":[{"name":"Untitled","children":[{"name":"Document Saved","states":["visible","showing"],"onscreen":true}]}]});
        assert!(super::observation_names_contain(&observation, "saved"));
        for node in [
            json!({"name":"Saved","states":["visible","showing"],"onscreen":false}),
            json!({"name":"Saved","states":["visible"]}),
            json!({"name":"Saved"}),
        ] {
            assert!(!super::observation_names_contain(
                &json!({"nodes":[node]}),
                "saved"
            ));
        }
        assert!(!super::observation_names_contain(
            &json!({"query":"saved","nodes":[{"name":"Untitled"}]}),
            "saved"
        ));
        let error = super::wait_for_desktop(&json!({"until":"soon","sessionId":"s"})).unwrap_err();
        assert!(error.contains("change or text"), "{error}");
        let error = super::paste(
            &json!({"sessionId":"s","text":""}),
            Path::new("/nonexistent"),
        )
        .unwrap_err();
        assert!(error.contains("non-empty"), "{error}");
    }

    fn trace_route_label(tool_name: &str, action: &str) -> String {
        let tool_name = match tool_name {
            "desktop_observe" | "desktop_act" | "desktop_input" | "desktop_launch_app" => tool_name,
            _ => "other_tool",
        };
        let action = match (tool_name, action) {
            ("desktop_act", "click" | "focus" | "set_text") => action,
            (
                "desktop_input",
                "pointer-move"
                | "pointer-click"
                | "pointer-double-click"
                | "pointer-triple-click"
                | "pointer-drag"
                | "paste"
                | "scroll"
                | "key"
                | "key-tap"
                | "key-chord"
                | "text",
            ) => action,
            ("desktop_launch_app", "list" | "launch") => action,
            _ => "other",
        };
        if action == "other" {
            tool_name.to_owned()
        } else {
            format!("{tool_name}:{action}")
        }
    }

    fn contains_rust_book_deep_link(value: &str) -> bool {
        // Inspect one text payload transiently; retain only the boolean below.
        let value = value.to_ascii_lowercase();
        [
            "/book/ch",
            "ch04-00-understanding-ownership.html",
            "ch04-02-references-and-borrowing.html",
            "ch04-03-slices.html",
            "#references-and-borrowing",
            "#string-slices",
        ]
        .iter()
        .any(|pattern| value.contains(pattern))
    }

    fn browser_workflow_acceptance_failure(
        trace: &BrowserAcceptanceTrace,
        output: &str,
        stop: &crate::agent::Stop,
    ) -> Option<&'static str> {
        if *stop != crate::agent::Stop::Finished || output.trim().is_empty() {
            return Some("provider_turn_incomplete");
        }
        if trace
            .routes
            .iter()
            .any(|route| !route.starts_with("desktop_"))
        {
            return Some("unexpected_tool_route");
        }
        if !trace.browser_seen || !trace.home_seen {
            return Some("browser_home_unverified");
        }
        if trace.known_deep_link_text_attempted {
            return Some("known_deep_link_typed_directly");
        }
        if !trace.ownership_seen || !trace.references_seen || !trace.slices_seen {
            return Some("required_page_unverified");
        }
        if !trace.slice_page_seen
            || !trace
                .url_values
                .iter()
                .any(|url| url.contains("ch04-00-understanding-ownership"))
            || !trace
                .url_values
                .iter()
                .any(|url| url.contains("ch04-03-slices"))
        {
            return Some("required_url_unverified");
        }
        if !trace.two_tab_navigation_seen {
            return Some("two_tab_state_unverified");
        }
        if trace.window_names.len() < 2 {
            return Some("tab_switch_unverified");
        }
        if !trace.page_sequence.windows(4).any(|pages| {
            pages.iter().all(|(title, _)| title == "The Slice Type")
                && pages[0].1.contains("ch04-03-slices")
                && pages[1].1.contains("#string-slices")
                && pages[2].1.contains("ch04-03-slices")
                && !pages[2].1.contains("#string-slices")
                && pages[3].1.contains("#string-slices")
        }) {
            return Some("back_forward_unverified");
        }
        if !trace.page_sequence.last().is_some_and(|(title, url)| {
            title == "References and Borrowing"
                && (url.ends_with("/book/ch04-02-references-and-borrowing.html")
                    || url.ends_with(
                        "/book/ch04-02-references-and-borrowing.html#references-and-borrowing",
                    ))
        }) {
            return Some("first_tab_preservation_unverified");
        }
        None
    }

    #[test]
    fn label_stack_errors_preserve_recovery_without_drawing_boxes() {
        let stack = json!({"windows": []});
        assert_eq!(label_window_stack(Ok(stack.clone()), true).unwrap(), stack);
        assert_eq!(
            label_window_stack(Err("stack unavailable".into()), false).unwrap(),
            Value::Null
        );
        let error = label_window_stack(Err("wmctrl is not installed; install wmctrl".into()), true)
            .unwrap_err();
        assert!(error.contains("install wmctrl"), "{error}");
        assert!(error.contains("without labels"), "{error}");
        assert!(!error.contains("with desktop_windows"), "{error}");
    }

    #[test]
    fn label_legend_numbers_controls_and_says_how_to_act() {
        let observation = json!({"revision": 7, "queryAmbiguous": false, "truncated": false});
        let save = json!({"role":"push button","name":"Save","targetId":"t-1","pointerTarget":{"x":0.25,"y":0.5}});
        let label = json!({"role":"label","name":"Untitled","targetId":null,"pointerTarget":null});
        let legend = label_legend(&observation, &[save, label.clone()], 0, 0);
        assert!(legend.contains("revision 7"));
        assert!(legend.contains("[1] push button \"Save\" targetId=t-1 pointer x=0.2500 y=0.5000"));
        assert!(legend.contains("[2] label \"Untitled\" (look only)"));
        assert!(!legend.contains("ambiguous"));
        let ambiguous = json!({"revision": 8, "queryAmbiguous": true});
        assert!(
            label_legend(&ambiguous, std::slice::from_ref(&label), 0, 0)
                .contains("refine labels.query")
        );
        assert!(
            label_legend(&observation, std::slice::from_ref(&label), 2, 0)
                .contains("2 more match(es) are covered")
        );
        assert!(
            label_legend(&observation, &[label], 0, 1)
                .contains("Occlusion is unknown for 1 match(es)")
        );
    }

    #[test]
    fn labels_skip_controls_covered_by_a_window_stacked_above() {
        let window = |title: &str, x: f64, y: f64| json!({"title": title, "pid": if title == "Editor" { 11 } else { 22 }, "visible": true, "x": x, "y": y, "width": 0.5, "height": 0.5});
        let windows = [json!({"windowId": "editor", "pid": 11, "title": "Editor"})];
        // Bottom to top: the editor, then a file manager over its right half.
        let stack = [window("Editor", 0.0, 0.0), window("Files", 0.3, 0.0)];
        let control = |name: &str, x: f64, pointer_x: f64| {
            json!({
                "name": name,
                "owningWindow": {"windowId": "editor", "name": "Editor"},
                "bounds": {"x": x, "y": 0.1, "width": 0.1, "height": 0.05},
                "pointerTarget": {"x": pointer_x, "y": 0.125},
            })
        };
        let open = control("Open", 0.05, 0.1);
        let edge = control("Edge", 0.25, 0.32);
        let save = control("Save", 0.35, 0.4);
        let unknown = json!({"name": "Unknown", "bounds": {"x": 0.35, "y": 0.1, "width": 0.1, "height": 0.05}});
        let kept = uncovered_labels(
            vec![open, edge, save, unknown],
            Some(&stack),
            Some(&windows),
        );
        assert_eq!((kept.hidden, kept.unknown), (1, 1));
        let names: Vec<&str> = kept
            .nodes
            .iter()
            .filter_map(|node| node["name"].as_str())
            .collect();
        assert_eq!(names, ["Open", "Edge"]);
        assert_eq!(kept.nodes[0]["pointerTarget"]["x"], 0.1);
        assert!(
            kept.nodes[1]["pointerTarget"].is_null(),
            "a covered click point is withheld"
        );

        let on_top = [window("Files", 0.3, 0.0), window("Editor", 0.0, 0.0)];
        let save = control("Save", 0.35, 0.4);
        assert_eq!(
            uncovered_labels(vec![save], Some(&on_top), Some(&windows))
                .nodes
                .len(),
            1
        );
    }

    #[test]
    fn labels_keep_one_to_three_pixel_strips_on_every_edge() {
        let windows = [json!({"windowId":"editor","pid":11})];
        let editor = json!({"pid":11,"visible":true,"x":0.0,"y":0.0,"width":1.0,"height":1.0});
        let rect = |x: f64, y: f64, width: f64, height: f64| json!({"x":x / WIDTH as f64,"y":y / HEIGHT as f64,"width":width / WIDTH as f64,"height":height / HEIGHT as f64});
        let node = json!({
            "owningWindow":{"windowId":"editor"},
            "bounds":rect(100.0, 100.0, 100.0, 100.0),
            "pointerTarget":{"x":150.0 / WIDTH as f64,"y":150.0 / HEIGHT as f64},
        });
        for pixels in 1..=3 {
            let strip = f64::from(pixels);
            for bounds in [
                rect(100.0 + strip, 100.0, 100.0 - strip, 100.0),
                rect(100.0, 100.0, 100.0 - strip, 100.0),
                rect(100.0, 100.0 + strip, 100.0, 100.0 - strip),
                rect(100.0, 100.0, 100.0, 100.0 - strip),
            ] {
                let mut occluder = bounds;
                occluder["visible"] = json!(true);
                let stack = [editor.clone(), occluder];
                let selection = uncovered_labels(vec![node.clone()], Some(&stack), Some(&windows));
                assert_eq!(
                    (selection.hidden, selection.unknown),
                    (0, 0),
                    "{pixels}px strip"
                );
                assert_eq!(selection.nodes.len(), 1);
                assert!(selection.nodes[0]["pointerTarget"].is_null());
            }
        }
        let clear = uncovered_labels(vec![node], Some(&[editor]), Some(&windows));
        assert_eq!(clear.nodes.len(), 1);
        assert!(!clear.nodes[0]["pointerTarget"].is_null());
    }

    #[test]
    fn labels_subtract_the_union_of_occluders_and_require_one_visible_pixel() {
        let windows = [json!({"windowId":"editor","pid":11})];
        let editor = json!({"pid":11,"visible":true});
        let node = json!({"owningWindow":{"windowId":"editor"},"bounds":{"x":0.0,"y":0.0,"width":0.5,"height":0.5}});
        let left = json!({"visible":true,"x":0.0,"y":0.0,"width":0.3,"height":0.5});
        let right = json!({"visible":true,"x":0.2,"y":0.0,"width":0.3,"height":0.5});
        let stack = [editor.clone(), left, right];
        let hidden = uncovered_labels(vec![node.clone()], Some(&stack), Some(&windows));
        assert_eq!(
            (hidden.nodes.len(), hidden.hidden, hidden.unknown),
            (0, 1, 0)
        );
        let mut small = node;
        small["bounds"]["width"] = json!(0.5 / WIDTH as f64);
        small["bounds"]["height"] = json!(1.0 / HEIGHT as f64);
        assert_eq!(
            uncovered_labels(
                vec![small.clone()],
                Some(std::slice::from_ref(&editor)),
                Some(&windows)
            )
            .hidden,
            1
        );
        small["bounds"]["width"] = json!(1.0 / WIDTH as f64);
        assert_eq!(
            uncovered_labels(vec![small], Some(&[editor]), Some(&windows))
                .nodes
                .len(),
            1
        );
    }

    #[test]
    fn rectangle_subtraction_preserves_disjoint_fragments_and_rejects_empty_bounds() {
        let rect = |x: f64, y: f64, width: f64, height: f64| {
            LabelRect::from_value(&json!({"x":x,"y":y,"width":width,"height":height})).unwrap()
        };
        let full = rect(0.0, 0.0, 10.0, 10.0);
        assert!(full.subtract(full).is_empty());
        assert_eq!(full.subtract(rect(10.0, 0.0, 5.0, 5.0)), [full]);
        let fragments = full.subtract(rect(2.0, 3.0, 4.0, 5.0));
        assert_eq!(
            fragments,
            [
                rect(0.0, 0.0, 10.0, 3.0),
                rect(0.0, 8.0, 10.0, 2.0),
                rect(0.0, 3.0, 2.0, 5.0),
                rect(6.0, 3.0, 4.0, 5.0),
            ]
        );
        for bounds in [
            json!({}),
            json!({"x":0,"y":0,"width":0,"height":1}),
            json!({"x":0,"y":0,"width":1,"height":-1}),
            json!({"x":1e308,"y":0,"width":1e308,"height":1}),
        ] {
            assert!(LabelRect::from_value(&bounds).is_none());
        }
    }

    #[test]
    fn menu_labels_use_their_popup_surface_without_exposing_covered_frame_controls() {
        let windows = [json!({"windowId":"editor","pid":11})];
        let editor = json!({"pid":11,"visible":true,"x":0.0,"y":0.0,"width":1.0,"height":1.0});
        let popup = json!({"pid":11,"occluderOnly":true,"visible":true,"x":0.2,"y":0.1,"width":0.3,"height":0.3});
        let menu = json!({"role":"menu item","inPopupMenu":true,"owningWindow":{"windowId":"editor"},"bounds":{"x":0.2,"y":0.1,"width":0.3,"height":0.3},"pointerTarget":{"x":0.3,"y":0.2}});
        let stack = [editor.clone(), popup.clone()];
        for role in ["menu item", "check menu item", "radio menu item"] {
            let mut item = menu.clone();
            item["role"] = json!(role);
            let selection = uncovered_labels(vec![item.clone()], Some(&stack), Some(&windows));
            assert_eq!(selection.nodes, [item]);
            assert_eq!((selection.hidden, selection.unknown), (0, 0));
        }
        let mut underlying = menu.clone();
        underlying["role"] = json!("push button");
        let selection = uncovered_labels(vec![underlying], Some(&stack), Some(&windows));
        assert!(selection.nodes.is_empty());
        assert_eq!(selection.hidden, 1);

        for pid in [json!(22), Value::Null, json!(0)] {
            let mut foreign = popup.clone();
            foreign["pid"] = pid;
            let selection = uncovered_labels(
                vec![menu.clone()],
                Some(&[editor.clone(), foreign]),
                Some(&windows),
            );
            assert!(selection.nodes.is_empty());
            assert_eq!(selection.hidden, 1);
        }
        let ambiguous = [editor.clone(), popup.clone(), popup.clone()];
        assert!(
            uncovered_labels(vec![menu.clone()], Some(&ambiguous), Some(&windows))
                .nodes
                .is_empty()
        );
        let mut cover = popup.clone();
        cover["pid"] = json!(22);
        let above = [editor.clone(), popup.clone(), cover];
        assert!(
            uncovered_labels(vec![menu.clone()], Some(&above), Some(&windows))
                .nodes
                .is_empty()
        );
        let mut partial = popup.clone();
        partial["width"] = json!(0.15);
        let partial_stack = [editor.clone(), popup.clone(), partial];
        let selection = uncovered_labels(vec![menu.clone()], Some(&partial_stack), Some(&windows));
        assert_eq!(selection.nodes.len(), 1);
        assert!(selection.nodes[0]["pointerTarget"].is_null());
        let mut hidden = popup;
        hidden["visible"] = json!(false);
        assert_eq!(
            uncovered_labels(vec![menu], Some(&[editor, hidden]), Some(&windows))
                .nodes
                .len(),
            1
        );
    }

    #[test]
    fn menu_bar_items_cannot_borrow_an_unrelated_same_pid_popup_surface() {
        let back = json!({"pid":11,"title":"Back","visible":true,"x":0.0,"y":0.0,"width":1.0,"height":1.0});
        let front = json!({"pid":11,"title":"Front","visible":true,"x":0.2,"y":0.0,"width":0.3,"height":0.1});
        let mut back_window = back.clone();
        back_window["windowId"] = json!("back");
        let mut front_window = front.clone();
        front_window["windowId"] = json!("front");
        let windows = [back_window, front_window];
        let popup = json!({"pid":11,"occluderOnly":true,"visible":true,"x":0.2,"y":0.1,"width":0.3,"height":0.3});
        let stack = [back, front, popup];
        let mut command = json!({"role":"menu item","name":"Help","inPopupMenu":false,"owningWindow":{"windowId":"back"},"bounds":{"x":0.25,"y":0.15,"width":0.1,"height":0.1},"pointerTarget":{"x":0.3,"y":0.2}});
        assert_eq!(
            label_window_owner(&command["owningWindow"], &windows, &stack),
            Some(0)
        );
        for context in [json!(false), Value::Null] {
            command["inPopupMenu"] = context;
            let selection = uncovered_labels(vec![command.clone()], Some(&stack), Some(&windows));
            assert!(selection.nodes.is_empty());
            assert_eq!((selection.hidden, selection.unknown), (1, 0));
        }
        command["inPopupMenu"] = json!(true);
        for role in ["menu", "popup menu", "menu bar", "push button"] {
            command["role"] = json!(role);
            let selection = uncovered_labels(vec![command.clone()], Some(&stack), Some(&windows));
            assert!(selection.nodes.is_empty());
            assert_eq!((selection.hidden, selection.unknown), (1, 0));
        }
    }

    #[test]
    fn labels_are_occluded_by_popups_but_never_owned_by_them() {
        let windows = [json!({"windowId":"editor","pid":11})];
        let editor = json!({"pid":11,"visible":true,"x":0.0,"y":0.0,"width":1.0,"height":1.0});
        let popup = json!({"pid":11,"occluderOnly":true,"visible":true,"x":0.2,"y":0.1,"width":0.3,"height":0.3});
        let node = json!({"owningWindow":{"windowId":"editor"},"bounds":{"x":0.25,"y":0.15,"width":0.1,"height":0.1}});
        let stack = [editor.clone(), popup.clone()];
        assert_eq!(
            label_window_owner(&node["owningWindow"], &windows, &stack),
            Some(0)
        );
        let selection = uncovered_labels(vec![node.clone()], Some(&stack), Some(&windows));
        assert_eq!((selection.hidden, selection.unknown), (1, 0));
        assert!(selection.nodes.is_empty());
        let below = [popup.clone(), editor];
        assert_eq!(
            uncovered_labels(vec![node.clone()], Some(&below), Some(&windows))
                .nodes
                .len(),
            1
        );
        assert_eq!(
            label_window_owner(&node["owningWindow"], &windows, &[popup]),
            None
        );
    }

    #[test]
    fn labels_match_unique_pids_without_cross_pid_title_fallbacks() {
        let owner = json!({"windowId":"editor"});
        let windows = [json!({"windowId":"editor", "pid":11, "title":"AT-SPI title"})];
        let stack = [
            json!({"pid":22,"title":"AT-SPI title"}),
            json!({"pid":11,"title":"X11 title"}),
        ];
        assert_eq!(label_window_owner(&owner, &windows, &stack), Some(1));
        assert_eq!(label_window_owner(&owner, &windows, &stack[..1]), None);
        assert_eq!(label_window_owner(&owner, &[], &stack), None);
        assert_eq!(label_window_owner(&json!({}), &windows, &stack), None);
        assert_eq!(
            label_window_owner(&owner, &[json!({"windowId":"editor","pid":0})], &stack),
            None
        );
    }

    #[test]
    fn labels_disambiguate_only_exact_titles_and_overlapping_rects_within_a_pid() {
        let owner = json!({"windowId":"editor"});
        let window = |id: &str, title: &str, x: f64| json!({"windowId":id,"pid":11,"title":title,"x":x,"y":0.0,"width":0.4,"height":0.5});
        let windows = [
            window("editor", "Editor", -0.1),
            window("other", "Editor", 0.6),
        ];
        let stack = [window("x1", "Editor", -0.2), window("x2", "Editor", 0.6)];
        assert_eq!(label_window_owner(&owner, &windows, &stack), Some(0));
        assert_eq!(
            label_window_owner(
                &owner,
                &windows,
                &[window("x1", "editor", -0.2), stack[1].clone()]
            ),
            None
        );
        assert_eq!(
            label_window_owner(
                &owner,
                &windows,
                &[window("x1", "Editor", 0.3), stack[1].clone()]
            ),
            None
        );
        assert_eq!(
            label_window_owner(&owner, &windows, &[stack[0].clone(), stack[0].clone()]),
            None
        );
        assert_eq!(
            label_window_owner(&owner, &[windows[0].clone(), windows[0].clone()], &stack),
            None
        );
        let mut hidden_peer = stack[0].clone();
        hidden_peer["visible"] = json!(false);
        assert_eq!(
            label_window_owner(&owner, &windows[..1], &[stack[0].clone(), hidden_peer]),
            None
        );
        let mut hidden_accessible = windows[0].clone();
        hidden_accessible["windowId"] = json!("hidden");
        assert_eq!(
            label_window_owner(
                &owner,
                &[windows[0].clone(), hidden_accessible],
                &stack[..1]
            ),
            None
        );
    }

    #[test]
    fn labels_remove_covered_controls_before_the_forty_box_limit() {
        let windows = [json!({"windowId":"editor","pid":11})];
        let stack = [
            json!({"pid":11,"visible":true,"x":-0.1,"y":0.0,"width":1.0,"height":1.0}),
            json!({"pid":22,"visible":true,"x":0.3,"y":0.0,"width":0.5,"height":1.0}),
        ];
        let control = |x| json!({"owningWindow":{"windowId":"editor"}, "bounds":{"x":x,"y":0.1,"width":0.1,"height":0.05}});
        let mut nodes = vec![control(0.4); capture::MAX_LABELS];
        nodes.extend(vec![control(0.0); capture::MAX_LABELS + 1]);
        let selected = uncovered_labels(nodes.clone(), Some(&stack), Some(&windows));
        assert_eq!(
            (selected.nodes.len(), selected.hidden, selected.unknown),
            (capture::MAX_LABELS, capture::MAX_LABELS, 0)
        );
        assert!(selected.nodes.iter().all(|node| node["bounds"]["x"] == 0.0));
        assert_eq!(uncovered_labels(nodes, None, Some(&windows)).unknown, 81);
        assert!(
            uncovered_labels(vec![], Some(&[]), Some(&[]))
                .nodes
                .is_empty()
        );
        assert_eq!(
            uncovered_labels(vec![control(0.0)], Some(&stack), None).unknown,
            1
        );
        let mut hidden_stack = stack.clone();
        hidden_stack[1]["visible"] = json!(false);
        assert_eq!(
            uncovered_labels(vec![control(0.4)], Some(&hidden_stack), Some(&windows))
                .nodes
                .len(),
            1
        );
        hidden_stack[0]["visible"] = json!(false);
        assert_eq!(
            uncovered_labels(vec![control(0.0)], Some(&hidden_stack), Some(&windows)).hidden,
            1
        );
    }

    #[test]
    fn labelled_screenshot_rejects_bad_labels_before_observing() {
        let workspace = Path::new("/nonexistent");
        let both =
            json!({"region":{"x":0,"y":0,"width":0.5,"height":0.5},"labels":{"query":"Save"}});
        assert!(
            labelled_screenshot(workspace, "s", &both)
                .unwrap_err()
                .contains("not both")
        );
        let extra = json!({"labels":{"query":"Save","limit":3}});
        assert!(
            labelled_screenshot(workspace, "s", &extra)
                .unwrap_err()
                .contains("only query")
        );
        let empty = json!({"labels":{"query":" "}});
        assert!(
            labelled_screenshot(workspace, "s", &empty)
                .unwrap_err()
                .contains("labels.query is required")
        );
    }

    /// Labels controls on a running managed desktop (for example after
    /// `gc desktop quick`); runs only with `GLASS_E2E=1`.
    #[test]
    fn labelled_screenshot_reaches_a_running_managed_desktop() {
        if std::env::var_os("GLASS_E2E").is_none() || !service_running() {
            return;
        }
        let status = Desktop::agent_status().unwrap();
        let session_id = status["sessionId"].as_str().unwrap();
        let workspace = Path::new(status["workspaceRoot"].as_str().unwrap());
        let apps =
            Desktop::agent_launch_app(&json!({"action":"list","sessionId":session_id})).unwrap();
        let mousepad = apps.to_string().contains("org.xfce.mousepad");
        if mousepad {
            Desktop::agent_launch_app(&json!({"action":"launch","sessionId":session_id,"desktopEntryId":"org.xfce.mousepad"}))
                .unwrap();
            std::thread::sleep(Duration::from_secs(4));
        }
        let query = if mousepad { "Mousepad" } else { "panel" };
        let result =
            labelled_screenshot(workspace, session_id, &json!({"labels":{"query":query}})).unwrap();
        assert!(result.contains("Numbered boxes mark"), "{result}");
        assert!(result.contains("\n[1] "), "{result}");
        if mousepad {
            assert!(
                result.contains("\n[3] "),
                "labels go past two matches: {result}"
            );
        }
        let path = result
            .split('`')
            .nth(1)
            .map(|path| workspace.join(path))
            .unwrap();
        let image = image::open(&path).unwrap().to_rgb8();
        assert_eq!(image.dimensions(), (WIDTH, HEIGHT));
        eprintln!("{result}");
    }

    #[test]
    fn screenshots_support_nested_projects_and_repeated_frames() {
        let root = std::env::temp_dir().join(format!(
            "gc-desktop-frame-{}",
            random_accessibility_revision().unwrap()
        ));
        let project = root.join("project");
        std::fs::create_dir_all(&project).unwrap();
        let frame = json!({"workspaceRoot":root,"sessionId":"abcdef","seq":1,"jpeg":base64::engine::general_purpose::STANDARD.encode([0xff,0xd8,0xff,0xd9])});
        let first = save_agent_frame(&project, &frame).unwrap();
        let second = save_agent_frame(&project, &frame).unwrap();
        assert_ne!(first, second);
        assert!(save_agent_frame(&std::env::temp_dir(), &frame).is_err());
        assert_eq!(
            std::fs::read_dir(project.join(".gc-artifacts/desktop"))
                .unwrap()
                .count(),
            2
        );
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn coordinate_mapping_bounds_to_managed_framebuffer() {
        assert_eq!(
            input::coordinates(&json!({"x":0.0,"y":0.0})).unwrap(),
            (0, 0)
        );
        assert_eq!(
            input::coordinates(&json!({"x":1.0,"y":1.0})).unwrap(),
            (1279, 799)
        );
        assert!(input::coordinates(&json!({"x":1.1,"y":0.5})).is_err());
    }

    #[test]
    fn focus_verification_defaults_on_and_is_only_disabled_explicitly() {
        assert!(verify_focus_enabled(&json!({"action":"key-tap"})));
        assert!(verify_focus_enabled(&json!({"verifyFocus":true})));
        assert!(verify_focus_enabled(&json!({"verifyFocus":"false"})));
        assert!(!verify_focus_enabled(&json!({"verifyFocus":false})));
    }

    #[test]
    fn desktop_status_includes_nullable_frame_time() {
        let desktop = Desktop::new(std::env::temp_dir());
        let status = desktop.status();
        assert_eq!(status["frameTimeMs"], Value::Null);
    }

    pub(super) fn desktop_with_test_session(workspace: &Path, session_id: &str) -> Desktop {
        let desktop = Desktop::new(workspace.to_path_buf());
        let frames = Arc::new(Mutex::new(Frames::default()));
        *desktop.capture_session.lock().unwrap() = Some(CaptureSession {
            id: session_id.to_owned(),
            workspace: workspace.to_path_buf(),
            frames: frames.clone(),
        });
        *desktop.session.lock().unwrap() = Some(ManagedSession {
            id: session_id.to_owned(),
            display: ":test".into(),
            environment: process::Environment::Xfce,
            lifecycle: process::Lifecycle::Disposable,
            profile_id: None,
            workspace: workspace.to_path_buf(),
            owner: SessionOwner::Attached,
            auth_cookie: [0; 16],
            directory: workspace.to_path_buf(),
            xvfb: None,
            desktop: None,
            capture: None,
            capture_started_at: None,
            capture_retry_at: None,
            frames,
            session_bus_address: String::new(),
            _profile_lock: None,
            accessibility_revision: 1,
            accessibility_registry_ready: false,
            accessibility_targets: HashMap::new(),
            accessibility_windows: HashMap::new(),
            lease: Lease::Agent,
            held_buttons: HashSet::new(),
            held_keys: HashSet::new(),
            scroll_x_remainder: 0.0,
            scroll_y_remainder: 0.0,
            last_launch_error: None,
        });
        desktop
    }

    fn install_capture_frame(desktop: &Desktop, seq: u64, content: u64, fill: u8) {
        let frames = desktop
            .capture_session
            .lock()
            .unwrap()
            .as_ref()
            .expect("test capture session")
            .frames
            .clone();
        frames.lock().unwrap().current = Some(capture::frame_for_test(seq, content, fill));
    }

    #[test]
    fn jpeg_frame_content_skip_waits_for_damage() {
        let root = std::env::temp_dir();
        let desktop = desktop_with_test_session(&root, "jpeg-session");
        install_capture_frame(&desktop, 1, 7, 32);
        assert!(
            desktop
                .frame_after_unless_content_for_session(
                    Some("jpeg-session"),
                    0,
                    Duration::from_millis(10),
                    7,
                )
                .unwrap()
                .is_none()
        );
        install_capture_frame(&desktop, 2, 8, 48);
        let frame = desktop
            .frame_after_unless_content_for_session(
                Some("jpeg-session"),
                0,
                Duration::from_millis(10),
                7,
            )
            .unwrap()
            .expect("changed frame");
        assert_eq!(frame.2, 2);
        assert_eq!(frame.4.content, 8);
    }

    #[test]
    fn realtime_video_skips_damage_repeats_but_forces_a_fresh_keyframe() {
        let root = std::env::temp_dir();
        let desktop = desktop_with_test_session(&root, "video-session");
        install_capture_frame(&desktop, 1, 7, 32);
        assert!(
            desktop
                .video_frame_after_for_session(
                    Some("video-session"),
                    0,
                    Duration::from_millis(10),
                    Some(7),
                    video::DEFAULT_VIDEO_BITRATE,
                    false,
                )
                .unwrap()
                .is_none(),
            "an unchanged capture must not consume encoder CPU or network bandwidth"
        );
        let forced = desktop
            .video_frame_after_for_session(
                Some("video-session"),
                0,
                Duration::from_millis(10),
                Some(7),
                video::DEFAULT_VIDEO_BITRATE,
                true,
            )
            .unwrap()
            .expect("a forced keyframe bypasses damage skipping");
        assert_eq!(forced["seq"], 1);
        assert_eq!(forced["keyframe"], true);
        assert!(!forced["h264"].as_str().unwrap_or_default().is_empty());
    }

    #[test]
    fn realtime_video_restarts_the_reference_chain_for_a_replaced_session() {
        let root = std::env::temp_dir();
        let desktop = desktop_with_test_session(&root, "video-session-a");
        install_capture_frame(&desktop, 1, 1, 32);
        let first = desktop
            .video_frame_after_for_session(
                Some("video-session-a"),
                0,
                Duration::from_millis(10),
                None,
                video::DEFAULT_VIDEO_BITRATE,
                false,
            )
            .unwrap()
            .expect("first session frame");
        assert_eq!(first["keyframe"], true);

        let frames = Arc::new(Mutex::new(Frames::default()));
        frames.lock().unwrap().current = Some(capture::frame_for_test(1, 1, 48));
        *desktop.capture_session.lock().unwrap() = Some(CaptureSession {
            id: "video-session-b".into(),
            workspace: root.clone(),
            frames,
        });
        let replacement = desktop
            .video_frame_after_for_session(
                Some("video-session-b"),
                0,
                Duration::from_millis(10),
                None,
                video::DEFAULT_VIDEO_BITRATE,
                false,
            )
            .unwrap()
            .expect("replacement session frame");
        assert_eq!(
            replacement["keyframe"], true,
            "the replacement desktop must never reference the previous session's pixels"
        );
    }

    #[test]
    fn realtime_input_release_is_session_bound_and_safe_when_idle() {
        let root = std::env::temp_dir();
        let desktop = desktop_with_test_session(&root, "current-session");
        assert!(desktop.release_input_for_session("old-session").is_err());
        let released = desktop
            .release_input_for_session("current-session")
            .unwrap();
        assert_eq!(released["released"], true);
        assert_eq!(released["buttons"], 0);
        assert_eq!(released["keys"], 0);
    }

    #[test]
    fn owner_direct_input_bypasses_agent_lease_but_not_read_only_posture() {
        let root = std::env::temp_dir();
        let desktop = desktop_with_test_session(&root, "owner-input-session");
        desktop
            .session
            .lock()
            .unwrap()
            .as_mut()
            .expect("test session")
            .lease = Lease::Human;
        let error = desktop
            .owner_input_for_session(
                Some("owner-input-session"),
                &json!({"action":"not-a-real-action"}),
            )
            .expect_err("invalid input must fail after the owner lease check");
        assert!(
            !matches!(error, InputError::LeaseConflict(_)),
            "owner-direct input must not depend on the Core agent lease: {error:?}"
        );

        desktop
            .session
            .lock()
            .unwrap()
            .as_mut()
            .expect("test session")
            .lease = Lease::ReadOnly;
        assert!(matches!(
            desktop.owner_input_for_session(
                Some("owner-input-session"),
                &json!({"action":"not-a-real-action"})
            ),
            Err(InputError::LeaseConflict("read-only"))
        ));
    }

    #[test]
    fn control_handoff_rejects_a_replaced_session_and_confirms_ownership() {
        let root = std::env::temp_dir();
        let desktop = desktop_with_test_session(&root, "current-session");
        assert!(
            desktop
                .set_lease_for_session("take-control", Some("old-session"))
                .is_err()
        );
        let human = desktop
            .set_lease_for_session("take-control", Some("current-session"))
            .unwrap();
        assert_eq!(human["lease"], "human");
        assert_eq!(human["sessionId"], "current-session");
        let agent = desktop
            .set_lease_for_session("return-to-agent", Some("current-session"))
            .unwrap();
        assert_eq!(agent["lease"], "agent");
    }

    fn agent_bridge_request(desktop: Arc<Desktop>, request: Value) -> Value {
        let (mut client, server) = UnixStream::pair().unwrap();
        let worker = thread::spawn(move || handle_agent_request(server, desktop));
        serde_json::to_writer(&mut client, &request).unwrap();
        client.write_all(b"\n").unwrap();
        let mut response = String::new();
        BufReader::new(client)
            .read_to_string(&mut response)
            .unwrap();
        worker.join().unwrap().unwrap();
        serde_json::from_str(&response).unwrap()
    }

    #[test]
    fn agent_bridge_requires_and_checks_the_captured_session_for_every_operation() {
        let root = std::env::temp_dir().join(format!(
            "gc-desktop-session-binding-{}-{}",
            std::process::id(),
            crate::auth::random(8).unwrap()
        ));
        std::fs::create_dir_all(&root).unwrap();
        let desktop = Arc::new(desktop_with_test_session(&root, "active-session"));
        for request in [
            json!({"action":"input","value":{"action":"key-tap","key":"A"}}),
            json!({"action":"observe","value":{"query":"window"}}),
            json!({"action":"frame"}),
        ] {
            let response = agent_bridge_request(desktop.clone(), request);
            assert_eq!(
                response["error"],
                "sessionId is required from desktop_status"
            );
        }
        for request in [
            json!({"action":"input","value":{"sessionId":"stale-session","action":"key-tap","key":"A"}}),
            json!({"action":"observe","value":{"sessionId":"stale-session","query":"window"}}),
            json!({"action":"frame","sessionId":"stale-session"}),
        ] {
            let response = agent_bridge_request(desktop.clone(), request);
            assert!(
                response["error"]
                    .as_str()
                    .unwrap()
                    .contains("managed desktop session changed")
            );
        }
        assert!(desktop
            .act_accessibility(&json!({"sessionId":"stale-session","revision":1,"targetId":"old","action":"click"}))
            .unwrap_err()
            .contains("managed desktop session changed"));
        assert!(
            desktop
                .launch_app(&json!({"action":"list","sessionId":"stale-session"}))
                .unwrap_err()
                .contains("managed desktop session changed")
        );
        let current_frame = desktop
            .frame_after_for_session(Some("active-session"), 0, Duration::ZERO)
            .unwrap();
        assert!(current_frame.is_none());
        drop(desktop);
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn stale_window_selector_error_names_unscoped_refresh_path() {
        assert!(STALE_WINDOW_SELECTOR_RECOVERY.contains("without windowId"));
        assert!(STALE_WINDOW_SELECTOR_RECOVERY.contains("fresh visible windowId"));
        assert!(STALE_WINDOW_SELECTOR_RECOVERY.contains("windows list"));
    }

    #[test]
    fn accessibility_registry_readiness_requires_observed_applications_and_nodes() {
        assert!(!accessibility_registry_is_ready(&json!({
            "applications": [],
            "nodesVisited": 12
        })));
        assert!(!accessibility_registry_is_ready(&json!({
            "applications": ["xfce4-session"],
            "nodesVisited": 0
        })));
        assert!(accessibility_registry_is_ready(&json!({
            "applications": ["xfce4-session"],
            "nodesVisited": 1
        })));
    }

    #[test]
    fn gnome_reusable_capability_reports_runtime_readiness() {
        let desktop = Desktop::new(std::env::temp_dir());
        let status = desktop.status();
        let gnome = status["capabilities"]
            .as_array()
            .unwrap()
            .iter()
            .find(|capability| {
                capability["environment"] == "gnome" && capability["lifecycle"] == "reusable"
            })
            .expect("status should describe the reusable GNOME option");

        let reason = process::environment_dependency_error(process::Environment::Gnome);
        assert_eq!(gnome["available"], reason.is_none());
        if let Some(reason) = reason {
            assert_eq!(gnome["reason"], reason);
        }
    }

    #[test]
    fn profile_lock_rejects_symlinked_storage_before_writing() {
        let root = std::env::temp_dir().join(format!(
            "glass-desktop-lock-root-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap_or_default()
                .as_nanos()
        ));
        std::fs::create_dir_all(&root).unwrap();
        let outside = root.join("outside");
        std::fs::create_dir(&outside).unwrap();
        std::fs::set_permissions(&outside, std::fs::Permissions::from_mode(0o755)).unwrap();
        let storage = root.join("desktop");
        std::os::unix::fs::symlink(&outside, &storage).unwrap();
        let mut desktop = Desktop::new(root.join("workspace"));
        desktop.root = storage;

        assert!(desktop.lock_managed_profile().is_err());
        assert!(!outside.join("profile-locks").exists());
        assert_eq!(
            std::fs::symlink_metadata(&outside)
                .unwrap()
                .permissions()
                .mode()
                & 0o777,
            0o755
        );
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn text_input_scroll_deltas_are_bounded() {
        assert_eq!(input::bounded_delta(1000.0), 20);
        assert_eq!(input::bounded_delta(-1000.0), -20);
    }

    #[test]
    fn typed_desktop_actions_and_bounded_post_action_waits_are_enforced() {
        assert_eq!(DesktopAction::parse("click").unwrap(), DesktopAction::Click);
        assert_eq!(DesktopAction::parse("focus").unwrap(), DesktopAction::Focus);
        assert_eq!(
            DesktopAction::parse("set_text").unwrap(),
            DesktopAction::SetText
        );
        let parse_error = DesktopAction::parse("drag").expect_err("typed parse must fail");
        assert!(
            parse_error.starts_with("action must be click, focus, or set_text"),
            "{parse_error}"
        );
        assert_eq!(DesktopAction::Click.as_str(), "click");
        assert_eq!(DesktopAction::Focus.as_str(), "focus");
        assert_eq!(DesktopAction::SetText.as_str(), "set_text");

        let (satisfied, state) = post_action_wait_until(|| true, Duration::from_secs(1));
        assert!(satisfied);
        assert_eq!(state, "satisfied");
        let (satisfied, state) = post_action_wait_until(|| false, Duration::from_millis(1));
        assert!(!satisfied);
        assert_eq!(state, "pending");
    }

    #[test]
    fn generated_display_does_not_select_login_display() {
        let id = "00000000000000000000000000000000";
        assert!(process::choose_display(id) >= 100);
    }

    #[test]
    fn reusable_xfce_session_survives_gateway_restart_and_deletes_explicitly() {
        if std::env::var_os("GLASS_DESKTOP_REUSABLE_E2E").as_deref()
            != Some(std::ffi::OsStr::new("1"))
        {
            return;
        }

        reusable_desktop_acceptance(process::Environment::Xfce);
    }

    #[test]
    fn reusable_gnome_session_survives_restart_and_supports_agent_tools() {
        if std::env::var_os("GLASS_DESKTOP_GNOME_E2E").as_deref() != Some(std::ffi::OsStr::new("1"))
        {
            return;
        }
        reusable_desktop_acceptance(process::Environment::Gnome);
    }

    fn reusable_desktop_acceptance(environment: process::Environment) {
        let root = std::env::temp_dir().join(format!(
            "glass-desktop-reusable-e2e-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let configured_workspace = root.join("connect-workspace");
        std::fs::create_dir_all(&configured_workspace).unwrap();
        let desktop_root = root.join("desktop");
        let profile = desktop_root.join("profiles/default");
        let saved_home = profile.join("home");
        let saved_workspace = if environment == process::Environment::Gnome {
            configured_workspace.clone()
        } else {
            profile.join("workspace")
        };
        let supervisor_profile = profile.clone();
        let supervisor_workspace = saved_workspace.clone();
        let supervisor = thread::spawn(move || {
            supervisor::run(&supervisor_profile, &supervisor_workspace, environment)
        });
        struct StopSupervisor(PathBuf);
        impl Drop for StopSupervisor {
            fn drop(&mut self) {
                let _ = supervisor::stop(&self.0);
            }
        }
        let _stop_supervisor = StopSupervisor(profile.clone());
        let startup_deadline = Instant::now() + Duration::from_secs(60);
        let mut descriptor = None;
        while Instant::now() < startup_deadline {
            match supervisor::status(&profile) {
                Ok(Some(value)) => {
                    descriptor = Some(value);
                    break;
                }
                Ok(None) => thread::sleep(Duration::from_millis(100)),
                Err(error) => panic!("reusable XFCE supervisor status failed: {error}"),
            }
        }
        let descriptor = descriptor.expect("reusable XFCE supervisor starts within 60 seconds");
        let session_id = descriptor["sessionId"].as_str().unwrap().to_owned();

        let mut gateway_a = Desktop::new(configured_workspace.clone());
        gateway_a.root = desktop_root.clone();
        let deadline = Instant::now() + Duration::from_secs(10);
        let mut attached_a = Value::Null;
        while Instant::now() < deadline {
            let status = gateway_a.status();
            if status["sessionId"] == session_id && status["available"] == true {
                attached_a = status;
                break;
            }
            thread::sleep(Duration::from_millis(100));
        }
        assert_eq!(attached_a["sessionId"], session_id);
        assert_eq!(attached_a["environment"], environment.as_str());
        assert_eq!(attached_a["lifecycle"], "reusable");
        std::fs::write(saved_home.join("restart-marker"), "kept").unwrap();
        std::fs::write(saved_workspace.join("restart-marker"), "kept").unwrap();
        gateway_a.set_lease("take-control").unwrap();

        gateway_a.gateway_shutdown();
        drop(gateway_a);

        let mut gateway_b = Desktop::new(configured_workspace);
        gateway_b.root = desktop_root;
        let deadline = Instant::now() + Duration::from_secs(10);
        let mut attached = Value::Null;
        while Instant::now() < deadline {
            let status = gateway_b.status();
            if status["sessionId"] == session_id && status["available"] == true {
                attached = status;
                break;
            }
            thread::sleep(Duration::from_millis(100));
        }
        assert_eq!(
            attached["sessionId"],
            session_id,
            "reattached status: {}",
            gateway_b.status()
        );
        assert_eq!(attached["lease"], "human");
        assert_eq!(attached["lifecycle"], "reusable");
        assert_eq!(attached["profileId"], DEFAULT_PROFILE_ID);
        assert_eq!(
            attached["workspaceRoot"],
            saved_workspace.to_string_lossy().as_ref()
        );
        assert!(saved_home.join("restart-marker").is_file());
        assert!(saved_workspace.join("restart-marker").is_file());

        if environment == process::Environment::Gnome {
            gateway_b.set_lease("return-to-agent").unwrap();
            assert_eq!(
                gateway_b
                    .input_for_session(
                        Lease::Agent,
                        Some(&session_id),
                        &json!({"action":"pointer-move","x":0.4,"y":0.4})
                    )
                    .unwrap()["sent"],
                true
            );
            let listed = gateway_b
                .launch_app(&json!({"action":"list","sessionId":session_id}))
                .unwrap();
            let file_manager = listed["applications"]
                .as_array()
                .unwrap()
                .iter()
                .find(|app| {
                    app["desktopEntryId"]
                        .as_str()
                        .is_some_and(|id| id.contains("Nautilus"))
                })
                .expect("GNOME file manager must be discoverable");
            gateway_b.launch_app(&json!({"action":"launch","sessionId":session_id,"desktopEntryId":file_manager["desktopEntryId"]})).unwrap();
            let deadline = Instant::now() + Duration::from_secs(15);
            let mut accessible = false;
            while Instant::now() < deadline {
                if gateway_b
                    .observe_accessibility_scoped(Some(&session_id), None, None)
                    .is_ok_and(|snapshot| accessibility_registry_is_ready(&snapshot))
                {
                    accessible = true;
                    break;
                }
                thread::sleep(Duration::from_millis(200));
            }
            assert!(
                accessible,
                "GNOME must expose accessible applications to the agent"
            );
            let (_, workspace_root, seq, captured, frame) = gateway_b
                .frame_after_for_session(Some(&session_id), 0, Duration::from_secs(2))
                .unwrap()
                .unwrap();
            let evidence = json!({"sessionId":session_id,"workspaceRoot":workspace_root,"seq":seq,"capturedAtMs":captured,"jpeg":base64::engine::general_purpose::STANDARD.encode(frame.jpeg().unwrap())});
            assert!(
                save_agent_frame(&saved_workspace, &evidence).is_ok(),
                "Agent screenshot must use the connected workspace"
            );
            gateway_b
                .input_for_session(
                    Lease::Agent,
                    Some(&session_id),
                    &json!({"action":"key-chord","keys":["Control","l"]}),
                )
                .unwrap();
        }

        assert_eq!(gateway_b.stop().unwrap()["stopped"], true);
        assert!(supervisor.join().unwrap().is_ok());
        assert!(saved_home.is_dir());
        assert!(saved_workspace.join("restart-marker").is_file());
        assert_eq!(
            gateway_b.delete_profile(DEFAULT_PROFILE_ID).unwrap()["deleted"],
            true
        );
        assert!(!profile.exists());
        if environment == process::Environment::Gnome {
            assert!(
                saved_workspace.join("restart-marker").is_file(),
                "Deleting a desktop profile must preserve the connected workspace"
            );
        }
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn input_is_rejected_when_the_other_participant_holds_the_lease() {
        assert!(require_lease(Lease::Agent, Lease::Agent).is_ok());
        assert!(matches!(
            require_lease(Lease::Agent, Lease::Human),
            Err(InputError::LeaseConflict("human"))
        ));
        assert!(matches!(
            require_lease(Lease::Human, Lease::Agent),
            Err(InputError::LeaseConflict("agent"))
        ));
    }

    #[test]
    fn read_only_lease_refuses_input_while_observation_remains_available() {
        let root = std::env::temp_dir().join(format!(
            "gc-desktop-readonly-lease-{}-{}",
            std::process::id(),
            crate::auth::random(8).unwrap()
        ));
        std::fs::create_dir_all(&root).unwrap();
        let desktop = desktop_with_test_session(&root, "read-only-session");
        let lease = desktop
            .set_lease_for_session("read-only", Some("read-only-session"))
            .unwrap();
        assert_eq!(lease["lease"], "read-only");
        assert_eq!(desktop.status()["lease"], "read-only");

        let error = desktop
            .input(Lease::Agent, &json!({"action":"key-tap","key":"A"}))
            .unwrap_err();
        assert_eq!(error.lease(), Some("read-only"));
        assert!(error.message().contains("read-only"));

        let human_error = desktop
            .input(Lease::Human, &json!({"action":"key-tap","key":"A"}))
            .unwrap_err();
        assert_eq!(human_error.lease(), Some("read-only"));

        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn browser_model_error_categories_never_retain_error_text() {
        let canary = "private typed text CANARY-9841";
        assert_eq!(
            desktop_tool_error_category(
                "desktop_observe",
                &format!("query must contain 1–8 words: {canary}")
            ),
            "invalid_query"
        );
        assert_eq!(
            desktop_tool_error_category(
                "desktop_observe",
                &format!("Accessibility observation exceeded its 12s limit: {canary}")
            ),
            "observation_timeout"
        );
        assert_eq!(
            desktop_tool_error_category(
                "desktop_act",
                &format!("target revision is stale: {canary}")
            ),
            "stale_observation"
        );
        assert_eq!(
            desktop_tool_error_category("desktop_act", "query matched two targets"),
            "ambiguous_match"
        );
        assert_eq!(
            desktop_tool_error_category("desktop_observe", "tree is truncated"),
            "incomplete_observation"
        );
        assert_eq!(
            desktop_tool_error_category("desktop_input", "The human currently holds the lease"),
            "session_or_lease_rejected"
        );
        assert_eq!(
            desktop_tool_error_category(
                "desktop_act",
                "Target reports no recognized accessibility click action"
            ),
            "unsupported_action"
        );
        assert!(contains_rust_book_deep_link(
            "https://doc.rust-lang.org/book/ch04-03-slices.html"
        ));
        assert!(contains_rust_book_deep_link(
            "/book/ch04-02-references-and-borrowing.html"
        ));
        assert!(contains_rust_book_deep_link("ch04-03-slices.html"));
        assert!(contains_rust_book_deep_link("#string-slices"));
        assert!(!contains_rust_book_deep_link(
            "https://doc.rust-lang.org/book/"
        ));

        let mut trace = BrowserAcceptanceTrace::default();
        trace.record_tool_error("desktop_act", &format!("unsupported action: {canary}"));
        let report = trace.report("acceptance_failed", false, 10);
        let serialized = report.to_string();
        assert!(serialized.contains("unsupported_action"));
        assert!(!serialized.contains(canary));
        let mut unknown = BrowserAcceptanceTrace::default();
        unknown.record_tool_error("tool-with-private-identifier", "failed");
        assert!(
            unknown
                .report("failed", false, 0)
                .to_string()
                .contains("unknown_tool:tool_error")
        );
    }

    #[test]
    fn browser_model_trace_persists_only_bounded_private_evidence() {
        let mut trace = BrowserAcceptanceTrace::default();
        for _ in 0..=MAX_BROWSER_ACCEPTANCE_ROUTES {
            trace.record_route("desktop_observe".to_owned());
        }
        trace.record_tool_error("desktop_input", "invalid text: NEVER-PERSIST-CANARY-5628");
        trace
            .url_values
            .push("https://doc.rust-lang.org/book/ch04-03-slices.html#string-slices".to_owned());
        trace.window_names.push("The Slice Type".to_owned());
        let report = trace.report("provider_turn_stopped", false, 2500);
        let path = persist_browser_acceptance_trace(&report).unwrap();
        let metadata = std::fs::metadata(&path).unwrap();
        assert_eq!(metadata.permissions().mode() & 0o777, 0o600);
        let contents = std::fs::read_to_string(&path).unwrap();
        assert!(contents.len() <= MAX_BROWSER_ACCEPTANCE_TRACE_BYTES);
        assert!(contents.contains("ch04-03-slices.html#string-slices"));
        assert!(contents.contains("The Slice Type"));
        assert!(contents.contains("input_rejected"));
        assert!(!contents.contains("NEVER-PERSIST-CANARY-5628"));
        assert_eq!(
            report["routes"].as_array().unwrap().len(),
            MAX_BROWSER_ACCEPTANCE_ROUTES
        );
        assert_eq!(report["toolCalls"], MAX_BROWSER_ACCEPTANCE_ROUTES + 1);
        assert_eq!(report["routesTruncated"], true);
        std::fs::remove_file(path).unwrap();
    }

    #[test]
    fn browser_model_trace_cannot_mark_an_unverified_workflow_accepted() {
        let trace = BrowserAcceptanceTrace::default();
        let failure = browser_workflow_acceptance_failure(
            &trace,
            "some provider response",
            &crate::agent::Stop::Finished,
        );
        assert_eq!(failure, Some("browser_home_unverified"));
        assert_eq!(
            browser_workflow_acceptance_failure(
                &trace,
                "some provider response",
                &crate::agent::Stop::ToolBudget,
            ),
            Some("provider_turn_incomplete")
        );
        assert_eq!(
            trace.report(failure.unwrap(), false, 10)["acceptanceComplete"],
            false
        );

        let mut completed = BrowserAcceptanceTrace {
            routes: vec!["desktop_observe".to_owned()],
            browser_seen: true,
            home_seen: true,
            ownership_seen: true,
            references_seen: true,
            slices_seen: true,
            slice_page_seen: true,
            two_tab_navigation_seen: true,
            url_values: vec![
                "https://doc.rust-lang.org/book/ch04-00-understanding-ownership.html".to_owned(),
                "https://doc.rust-lang.org/book/ch04-03-slices.html".to_owned(),
            ],
            page_sequence: vec![
                (
                    "The Slice Type".to_owned(),
                    "https://doc.rust-lang.org/book/ch04-03-slices.html".to_owned(),
                ),
                (
                    "The Slice Type".to_owned(),
                    "https://doc.rust-lang.org/book/ch04-03-slices.html#string-slices".to_owned(),
                ),
                (
                    "The Slice Type".to_owned(),
                    "https://doc.rust-lang.org/book/ch04-03-slices.html".to_owned(),
                ),
                (
                    "The Slice Type".to_owned(),
                    "https://doc.rust-lang.org/book/ch04-03-slices.html#string-slices".to_owned(),
                ),
                (
                    "References and Borrowing".to_owned(),
                    "https://doc.rust-lang.org/book/ch04-02-references-and-borrowing.html"
                        .to_owned(),
                ),
            ],
            window_names: vec![
                "References and Borrowing".to_owned(),
                "The Slice Type".to_owned(),
            ],
            ..BrowserAcceptanceTrace::default()
        };
        completed.tool_calls = 1;
        assert_eq!(
            browser_workflow_acceptance_failure(
                &completed,
                "verified",
                &crate::agent::Stop::Finished,
            ),
            None
        );
        assert_eq!(
            completed.report("accepted", true, 10)["acceptanceComplete"],
            true
        );
        completed.page_sequence[4].1 =
            "https://doc.rust-lang.org/book/ch04-00-understanding-ownership.html#references-and-borrowing"
                .to_owned();
        assert_eq!(
            browser_workflow_acceptance_failure(
                &completed,
                "verified",
                &crate::agent::Stop::Finished,
            ),
            Some("first_tab_preservation_unverified")
        );
        completed.page_sequence[4] = (
            "References and Borrowing".to_owned(),
            "https://doc.rust-lang.org/book/ch04-02-references-and-borrowing.html".to_owned(),
        );
        completed.known_deep_link_text_attempted = true;
        assert_eq!(
            browser_workflow_acceptance_failure(
                &completed,
                "verified",
                &crate::agent::Stop::Finished,
            ),
            Some("known_deep_link_typed_directly")
        );
    }

    #[test]
    fn browser_model_trace_urls_are_public_rust_book_paths_without_query_strings() {
        assert_eq!(
            safe_rust_book_url(
                "https://doc.rust-lang.org/book/ch04-03-slices.html?token=private#string-slices"
            ),
            Some("https://doc.rust-lang.org/book/ch04-03-slices.html#string-slices".to_owned())
        );
        assert_eq!(
            safe_rust_book_url("doc.rust-lang.org/book/"),
            Some("https://doc.rust-lang.org/book/".to_owned())
        );
        assert_eq!(
            safe_rust_book_url("https://doc.rust-lang.org/book"),
            Some("https://doc.rust-lang.org/book".to_owned())
        );
        assert_eq!(
            safe_rust_book_url("https://doc.rust-lang.org/book/ch04-03-slices.html#string-slices"),
            Some("https://doc.rust-lang.org/book/ch04-03-slices.html#string-slices".to_owned())
        );
        assert_eq!(
            safe_rust_book_url("https://doc.rust-lang.org/book/ch04-03-slices.html#private-value"),
            None
        );
        assert_eq!(
            safe_rust_book_url("https://doc.rust-lang.org/book/#private-value"),
            None
        );
        assert_eq!(safe_rust_book_url("https://example.com/book/"), None);
        assert_eq!(safe_rust_book_url("https://doc.rust-lang.org/login"), None);
        assert_eq!(safe_browser_trace_title("private page title"), None);
        assert_eq!(
            safe_browser_trace_title("The Slice Type - The Rust Programming Language"),
            Some("The Slice Type")
        );
        assert_eq!(
            trace_route_label("desktop_input", "text"),
            "desktop_input:text"
        );
        assert_eq!(
            trace_route_label("desktop_input", "private typed value"),
            "desktop_input"
        );
        assert_eq!(
            trace_route_label("tool_with_user_text", "anything"),
            "other_tool"
        );
    }

    #[test]
    fn browser_model_prompt_has_one_sequential_tab_and_progress_contract() {
        let prompt = browser_model_workflow_prompt("test-session");
        assert!(prompt.contains("query `Chromium address`"));
        assert!(prompt.contains("Query `Chromium Toggle Table of Contents label`"));
        assert!(prompt.contains("Control+Tab and require a fresh complete, unambiguous focused"));
        assert!(
            prompt.contains("Control+Shift+Tab and require a fresh complete, unambiguous focused")
        );
        assert!(prompt.contains("Do not claim tab names if the browser does not expose them"));
        assert!(prompt.contains(
            "call desktop_act click only when that exact fresh node's actions includes click"
        ));
        assert!(prompt.contains("After a stale error, discard all prior revisions and targets"));
        assert!(prompt.contains("complete and unambiguous and exactly one recognized URL value"));
        assert!(prompt.contains("visible browser window"));
        assert!(
            prompt.contains("currently visible `References and Borrowing` table-of-contents link")
        );
        assert!(prompt.contains("pointerTarget's normalized x and y"));
        assert!(prompt.contains("Do not guess coordinates"));
        assert!(prompt.contains("at most six steps"));
        assert!(prompt.contains("Control+Enter to open it in a second tab"));
        assert!(prompt.contains("Control+Shift+Tab"));
        assert!(prompt.contains("Never type a chapter or section URL directly"));
        assert!(prompt.contains("Two-tab success requires both addresses after their switches"));
        assert!(browser_model_system_prompt().len() < prompt.len());
    }

    #[test]
    fn browser_trace_requires_observed_two_tab_url_switches() {
        let mut trace = BrowserAcceptanceTrace::default();
        trace.record_tab_navigation_chord(&["Control".into(), "Tab".into()], None);
        trace.record_tab_address("https://doc.rust-lang.org/book/ch04-03-slices.html");
        assert!(!trace.two_tab_navigation_seen);

        trace.record_tab_navigation_chord(
            &["Control".into(), "Enter".into()],
            Some("https://doc.rust-lang.org/book/ch04-03-slices.html"),
        );
        assert!(!trace.second_tab_open_requested);
        trace.record_tab_navigation_chord(
            &["Control".into(), "Enter".into()],
            Some("https://doc.rust-lang.org/book/ch04-02-references-and-borrowing.html"),
        );
        assert!(trace.second_tab_open_requested);
        trace.record_tab_navigation_chord(&["Control".into(), "Tab".into()], None);
        trace.record_tab_address("https://doc.rust-lang.org/book/ch04-03-slices.html");
        assert!(!trace.two_tab_navigation_seen);

        trace.record_tab_navigation_chord(&["Control".into(), "Shift".into(), "Tab".into()], None);
        trace.record_tab_address(
            "https://doc.rust-lang.org/book/ch04-02-references-and-borrowing.html",
        );
        assert!(trace.two_tab_navigation_seen);

        let mut wrong_original_page = BrowserAcceptanceTrace::default();
        wrong_original_page.record_tab_navigation_chord(
            &["Control".into(), "Enter".into()],
            Some("https://doc.rust-lang.org/book/ch04-02-references-and-borrowing.html"),
        );
        wrong_original_page.record_tab_navigation_chord(&["Control".into(), "Tab".into()], None);
        wrong_original_page
            .record_tab_address("https://doc.rust-lang.org/book/ch04-03-slices.html");
        wrong_original_page
            .record_tab_navigation_chord(&["Control".into(), "Shift".into(), "Tab".into()], None);
        wrong_original_page
            .record_tab_address("https://doc.rust-lang.org/book/ch04-03-slices.html");
        assert!(!wrong_original_page.two_tab_navigation_seen);

        let mut stale_address = BrowserAcceptanceTrace::default();
        stale_address.record_tab_address(
            "https://doc.rust-lang.org/book/ch04-02-references-and-borrowing.html",
        );
        stale_address.invalidate_browser_address();
        let last_verified_url = stale_address.last_browser_address.clone();
        stale_address.record_tab_navigation_chord(
            &["Control".into(), "Enter".into()],
            last_verified_url.as_deref(),
        );
        assert!(!stale_address.second_tab_open_requested);
    }

    #[test]
    fn a_failed_launch_is_visible_to_wait_through_the_status_contract() {
        // The failure record lives in the session server-side; the wait
        // fast-path is exactly this extraction. The end-to-end half of this
        // behavior is covered by the managed-desktop e2e harness.
        let status = serde_json::json!({
            "sessionId": "test-launch-failure",
            "lastLaunchError": "launcher exited with status 1"
        });
        assert_eq!(
            launch_error_from_status(&status, "test-launch-failure").as_deref(),
            Some("launcher exited with status 1")
        );
        let cleared = serde_json::json!({
            "sessionId": "test-launch-failure",
            "lastLaunchError": null
        });
        assert_eq!(
            launch_error_from_status(&cleared, "test-launch-failure"),
            None,
            "a successful relaunch clears the record"
        );
    }

    #[test]
    fn browser_acceptance_recognizes_chrome_and_chromium_application_names() {
        assert!(is_browser_application("Google Chrome"));
        assert!(is_browser_application("Chromium"));
        assert!(!is_browser_application("Firefox"));
    }

    #[test]
    fn browser_acceptance_http_429_is_not_automatically_retried() {
        let error = browser_acceptance_provider_error(crate::provider::Error::Status(
            429,
            "rate limited".into(),
        ));
        assert!(matches!(error, crate::provider::Error::Transport(_)));
        assert!(!crate::provider::is_transient(&error));
    }

    #[test]
    fn scroll_pixels_accumulate_into_bounded_wheel_steps() {
        assert_eq!(scroll_ticks(20.0, 0.0).unwrap(), (0, 0.5));
        assert_eq!(scroll_ticks(20.0, 0.5).unwrap(), (1, 0.0));
        assert_eq!(scroll_ticks(-20.0, 0.0).unwrap(), (0, -0.5));
        assert_eq!(scroll_ticks(-20.0, -0.5).unwrap(), (-1, 0.0));
        assert_eq!(scroll_ticks(800.0, 0.0).unwrap(), (20, 0.0));
        assert!(scroll_ticks(800.1, 0.0).is_err());
        assert!(scroll_ticks(f64::NAN, 0.0).is_err());
    }

    #[test]
    fn managed_xfce_accessibility_observe_act_and_lease_e2e() {
        if std::env::var_os("GLASS_DESKTOP_A11Y_E2E").as_deref() != Some(std::ffi::OsStr::new("1"))
        {
            return;
        }

        let root = std::env::temp_dir().join(format!(
            "glass-desktop-a11y-e2e-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&root).unwrap();
        let workspace = root.join("workspace");
        std::fs::create_dir_all(&workspace).unwrap();
        let mut desktop = Desktop::new(workspace.clone());
        desktop.root = root.join("sessions");
        desktop.start().unwrap();
        let expected_saved_value = "glass desktop saved 7142";
        let saved_value_path = root.join("saved-value.txt");

        let (session_id, display, auth_file, session_bus, atspi_bus, home, runtime_directory) = {
            let guard = desktop.session.lock().unwrap();
            let session = guard.as_ref().unwrap();
            (
                session.id.clone(),
                session.display.clone(),
                session.directory.join("Xauthority"),
                session.session_bus_address.clone(),
                std::fs::read_to_string(session.directory.join("atspi-bus.address")).unwrap(),
                session.directory.join("home"),
                session.directory.join("runtime"),
            )
        };
        if std::env::var_os("GLASS_DESKTOP_BROWSER_MODEL_E2E").as_deref()
            == Some(std::ffi::OsStr::new("1"))
        {
            let outcome = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                run_live_browser_workflow(&desktop, &root, &session_id)
            }));
            let stop = desktop.stop().map_err(|error| error.to_string());
            let cleanup = if stop.is_ok() {
                std::fs::remove_dir_all(&root).map_err(|error| error.to_string())
            } else {
                Err("kept isolated test files because desktop.stop failed".to_owned())
            };
            if let Err(panic) = outcome {
                if let Err(error) = &stop {
                    eprintln!("managed browser test desktop cleanup failed: {error}");
                }
                if let Err(error) = &cleanup {
                    eprintln!("managed browser test file cleanup failed: {error}");
                }
                std::panic::resume_unwind(panic);
            }
            stop.unwrap_or_else(|error| panic!("stopping managed browser test desktop: {error}"));
            cleanup.unwrap_or_else(|error| panic!("removing managed browser test files: {error}"));
            return;
        }
        if std::env::var_os("GLASS_DESKTOP_A11Y_MODEL_E2E").as_deref()
            == Some(std::ffi::OsStr::new("1"))
        {
            run_live_mousepad_workflow(&desktop, &root, &session_id, &workspace);
            desktop.stop().unwrap();
            std::fs::remove_dir_all(&root).unwrap();
            return;
        }
        let mut registry_ready = false;
        let mut previous_applications = None;
        let registry_deadline = Instant::now() + Duration::from_secs(15);
        while Instant::now() < registry_deadline {
            if let Ok(snapshot) = desktop.observe_accessibility(Some(&session_id), None) {
                let mut applications = snapshot["applications"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .filter_map(Value::as_str)
                    .map(ToOwned::to_owned)
                    .collect::<Vec<_>>();
                applications.sort();
                if !applications.is_empty() && previous_applications.as_ref() == Some(&applications)
                {
                    registry_ready = true;
                    break;
                }
                previous_applications = Some(applications);
            } else {
                previous_applications = None;
            }
            thread::sleep(Duration::from_millis(100));
        }
        assert!(
            registry_ready,
            "isolated AT-SPI registry should accept a bounded observation before launching the test app"
        );
        let dialog_stderr_path = root.join("zenity-stderr.txt");
        let mut dialog = Command::new("zenity")
            .args([
                "--entry",
                "--title=Glass accessibility test",
                "--text=Enter a local test value",
                "--ok-label=Save",
            ])
            .env("DISPLAY", &display)
            .env("XAUTHORITY", &auth_file)
            .env("DBUS_SESSION_BUS_ADDRESS", &session_bus)
            .env("AT_SPI_BUS_ADDRESS", &atspi_bus)
            .env("GDK_BACKEND", "x11")
            .env_remove("WAYLAND_DISPLAY")
            .env_remove("WAYLAND_SOCKET")
            .env("GTK_A11Y", "atspi")
            .env("GTK_THEME", "Adwaita")
            .env_remove("NO_AT_BRIDGE")
            .env("HOME", &home)
            .env("XDG_CONFIG_HOME", home.join(".config"))
            .env("XDG_CACHE_HOME", home.join(".cache"))
            .env("XDG_DATA_HOME", home.join(".local/share"))
            .env("XDG_RUNTIME_DIR", &runtime_directory)
            .stdin(Stdio::null())
            .stdout(std::fs::File::create(&saved_value_path).unwrap())
            .stderr(std::fs::File::create(&dialog_stderr_path).unwrap())
            .spawn()
            .expect("start local dialog in isolated managed Xfce session");

        thread::scope(|scope| {
            let observation =
                scope.spawn(|| desktop.observe_accessibility(Some(&session_id), None));
            let frame_wait =
                scope.spawn(|| desktop.frame_after(u64::MAX, Duration::from_millis(400)));
            thread::sleep(Duration::from_millis(40));
            let started = Instant::now();
            let status = desktop.status();
            let status_elapsed = started.elapsed();
            assert!(status["available"].as_bool().unwrap_or(false));
            assert!(status["frameTimeMs"].as_u64().is_some());
            assert!(
                status_elapsed < Duration::from_millis(250),
                "desktop_status should stay responsive during AT-SPI observation, took {status_elapsed:?}"
            );

            let started = Instant::now();
            desktop
                .input(
                    Lease::Agent,
                    &json!({"action":"pointer-move","x":0.5,"y":0.5}),
                )
                .unwrap();
            let input_elapsed = started.elapsed();
            assert!(
                input_elapsed < Duration::from_millis(250),
                "raw input should not wait on AT-SPI observation, took {input_elapsed:?}"
            );
            assert_eq!(frame_wait.join().unwrap().unwrap(), None);
            let observed = observation.join().unwrap();
            assert!(
                observed.is_ok()
                    || observed
                        .unwrap_err()
                        .contains("changed while it was running")
            );
        });

        (|| {
            let mut snapshot = None;
            let mut last_snapshot = None;
            let dialog_deadline = Instant::now() + Duration::from_secs(20);
            while Instant::now() < dialog_deadline {
                if dialog.try_wait().unwrap().is_some() {
                    panic!("test dialog exited before accessibility observation");
                }
                if let Ok(value) =
                    desktop.observe_accessibility(Some(&session_id), Some("Zenity text"))
                {
                    last_snapshot = Some(value.clone());
                    let zenity_visible = value["applications"].as_array().is_some_and(|apps| {
                        apps.iter().any(|app| {
                            app.as_str()
                                .is_some_and(|name| name.to_ascii_lowercase().contains("zenity"))
                        })
                    });
                    let visible_dialog = value["nodes"].as_array().is_some_and(|nodes| {
                        nodes
                            .iter()
                            .any(|node| node["owningWindow"]["name"] == "Glass accessibility test")
                    });
                    let editable_target = value["nodes"].as_array().is_some_and(|nodes| {
                        nodes.iter().any(|node| {
                            node["application"] == "zenity"
                                && !node["targetId"].is_null()
                                && !node["value"].is_null()
                        })
                    });
                    if zenity_visible && visible_dialog && editable_target {
                        snapshot = Some(value);
                        break;
                    }
                }
                thread::sleep(Duration::from_millis(100));
            }
            let first = snapshot.unwrap_or_else(|| {
                let stderr = std::fs::read_to_string(&dialog_stderr_path).unwrap_or_default();
                let diagnostic = stderr
                    .lines()
                    .filter(|line| {
                        let line = line.to_ascii_lowercase();
                        line.contains("at-spi") || line.contains("accessibility") || line.contains("error")
                    })
                    .take(8)
                    .collect::<Vec<_>>()
                    .join("\n");
                panic!(
                    "managed Xfce accessibility tree becomes observable; latest: {last_snapshot:?}; diagnostics: {diagnostic}"
                )
            });
            assert!(
                first["applications"]
                    .as_array()
                    .is_some_and(|applications| {
                        applications.iter().any(|application| {
                            application
                                .as_str()
                                .is_some_and(|name| name.to_ascii_lowercase().contains("zenity"))
                        })
                    }),
                "application list should identify Zenity: {first}"
            );
            assert!(
                first["nodes"].as_array().is_some_and(|nodes| {
                    nodes
                        .iter()
                        .any(|node| node["owningWindow"]["name"] == "Glass accessibility test")
                }),
                "the snapshot should identify the test dialog that owns the field: {first}"
            );
            let first_target = test_target(&first, |node| node["editable"] == true);

            let save_search = desktop
                .observe_accessibility(Some(&session_id), Some("Zenity Save"))
                .unwrap();
            assert_eq!(save_search["query"], "Zenity Save");
            assert!(
                save_search["nodes"].as_array().is_some_and(|nodes| {
                    nodes
                        .iter()
                        .any(|node| node["name"] == "Save" && !node["targetId"].is_null())
                }),
                "semantic search should return the actionable Save control: {save_search}"
            );

            let second = desktop
                .observe_accessibility(Some(&session_id), Some("Zenity text"))
                .unwrap();
            let stale = desktop.act_accessibility(&json!({
                "sessionId": session_id,
                "revision": first["revision"],
                "targetId": first_target["targetId"],
                "action": "set_text",
                "text": "glass stale token",
            }));
            assert!(stale.unwrap_err().contains("stale"));

            let field = test_target(&second, |node| node["editable"] == true);
            let edited = desktop
                .act_accessibility(&json!({
                    "sessionId": session_id,
                    "revision": second["revision"],
                    "targetId": field["targetId"],
                    "action": "set_text",
                    "text": "glass accessibility probe",
                }))
                .unwrap_or_else(|error| panic!("could not edit target {field}: {error}"));
            assert_eq!(
                edited["verified"], true,
                "accessible text readback: {edited}"
            );
            assert_eq!(
                edited["value"], "glass accessibility probe",
                "desktop_act should return its fresh readback value"
            );

            let before_lease = desktop
                .observe_accessibility(Some(&session_id), Some("Zenity text"))
                .unwrap();
            let field = test_target(&before_lease, |node| node["editable"] == true);
            desktop.set_lease("take-control").unwrap();
            let blocked = desktop.act_accessibility(&json!({
                "sessionId": session_id,
                "revision": before_lease["revision"],
                "targetId": field["targetId"],
                "action": "set_text",
                "text": "must not be entered",
            }));
            assert_eq!(
                blocked.unwrap_err(),
                "Desktop input lease is held by the other participant"
            );
            desktop.set_lease("return-to-agent").unwrap();

            let output =
                run_accessibility_agent_turn(&desktop, &root, &session_id, expected_saved_value);
            assert!(
                !output.trim().is_empty(),
                "the agent should report completion"
            );
            for _ in 0..30 {
                if let Some(status) = dialog.try_wait().unwrap() {
                    assert!(
                        status.success(),
                        "Save button should accept the local dialog"
                    );
                    assert_eq!(
                        std::fs::read_to_string(&saved_value_path).unwrap().trim(),
                        expected_saved_value,
                        "the app should save the exact value requested from the agent"
                    );
                    return;
                }
                thread::sleep(Duration::from_millis(100));
            }
            panic!("accessible Save action did not close the local dialog");
        })();
        if dialog.try_wait().unwrap().is_none() {
            let _ = dialog.kill();
            let _ = dialog.wait();
        }

        if std::env::var_os("GLASS_DESKTOP_A11Y_MODEL_E2E").as_deref()
            == Some(std::ffi::OsStr::new("1"))
        {
            run_live_mousepad_workflow(&desktop, &root, &session_id, &workspace);
        } else {
            let mut mousepad = Command::new("mousepad")
                .args(["--disable-server"])
                .env("DISPLAY", &display)
                .env("XAUTHORITY", &auth_file)
                .env("DBUS_SESSION_BUS_ADDRESS", &session_bus)
                .env("AT_SPI_BUS_ADDRESS", &atspi_bus)
                .env("GDK_BACKEND", "x11")
                .env_remove("WAYLAND_DISPLAY")
                .env_remove("WAYLAND_SOCKET")
                .env("GTK_A11Y", "atspi")
                .env("GTK_THEME", "Adwaita")
                .env_remove("NO_AT_BRIDGE")
                .env("HOME", &home)
                .env("XDG_CONFIG_HOME", home.join(".config"))
                .env("XDG_CACHE_HOME", home.join(".cache"))
                .env("XDG_DATA_HOME", home.join(".local/share"))
                .env("XDG_RUNTIME_DIR", &runtime_directory)
                .current_dir(&workspace)
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(std::fs::File::create(root.join("mousepad-stderr.txt")).unwrap())
                .spawn()
                .expect("start Mousepad in the isolated managed desktop");
            let mousepad_deadline = Instant::now() + Duration::from_secs(18);
            let mut mousepad_snapshot = None;
            let mut last_mousepad_snapshot = None;
            while Instant::now() < mousepad_deadline {
                if let Ok(snapshot) =
                    desktop.observe_accessibility(Some(&session_id), Some("Mousepad text"))
                {
                    last_mousepad_snapshot = Some(snapshot.clone());
                    let mousepad_focused = snapshot["focusedWindow"]["application"]
                        .as_str()
                        .is_some_and(|name| name.to_ascii_lowercase().contains("mousepad"));
                    let mousepad_editable = snapshot["nodes"].as_array().is_some_and(|nodes| {
                        nodes.iter().any(|node| {
                            node["application"]
                                .as_str()
                                .is_some_and(|name| name.to_ascii_lowercase().contains("mousepad"))
                                && !node["targetId"].is_null()
                                && !node["value"].is_null()
                        })
                    });
                    if mousepad_focused && mousepad_editable {
                        mousepad_snapshot = Some(snapshot);
                        break;
                    }
                }
                if mousepad.try_wait().unwrap().is_some() {
                    panic!("Mousepad exited before its focused accessibility view appeared");
                }
                thread::sleep(Duration::from_millis(100));
            }
            let mousepad_snapshot = mousepad_snapshot.unwrap_or_else(|| {
                let stderr =
                    std::fs::read_to_string(root.join("mousepad-stderr.txt")).unwrap_or_default();
                panic!(
                    "Mousepad focused editable view was not observed; latest: {last_mousepad_snapshot:?}; diagnostics: {stderr}"
                );
            });
            let editor = test_target(&mousepad_snapshot, |node| {
                node["application"]
                    .as_str()
                    .is_some_and(|name| name.to_ascii_lowercase().contains("mousepad"))
                    && !node["value"].is_null()
            });
            let edited = desktop
                .act_accessibility(&json!({
                    "sessionId": session_id,
                    "revision": mousepad_snapshot["revision"],
                    "targetId": editor["targetId"],
                    "action": "set_text",
                    "text": "Mousepad AT-SPI focus probe — café 東京",
                }))
                .unwrap_or_else(|error| panic!("could not edit Mousepad target {editor}: {error}"));
            assert_eq!(edited["verified"], true, "Mousepad readback: {edited}");
            let _ = mousepad.kill();
            let _ = mousepad.wait();
        }
        desktop.stop().unwrap();
        std::fs::remove_dir_all(&root).unwrap();
    }

    fn test_target(snapshot: &Value, predicate: impl Fn(&Value) -> bool) -> Value {
        snapshot["nodes"]
            .as_array()
            .and_then(|nodes| {
                nodes
                    .iter()
                    .find(|node| !node["targetId"].is_null() && predicate(node))
            })
            .cloned()
            .unwrap_or_else(|| {
                panic!("expected accessible target missing from snapshot: {snapshot}")
            })
    }

    fn test_accessibility_tools() -> Vec<(String, String, String)> {
        crate::provider::desktop_tool_schemas(true)
            .into_iter()
            .filter(|(name, _, _)| matches!(name.as_str(), "desktop_observe" | "desktop_act"))
            .collect()
    }

    fn accessibility_test_prompt(session_id: &str) -> String {
        format!(
            "This is a test-owned isolated desktop session `{session_id}` with the agent input lease. Use only `desktop_observe` and `desktop_act` to inspect and operate its visible dialog. Target IDs are tied to the exact observation revision; use the fresh `observation` returned by each action before choosing another target. The dialog has one editable text field and a Save button. Do not use shell, files, screenshots, coordinates, or any other desktop session."
        )
    }

    fn live_desktop_tools() -> Vec<(String, String, String)> {
        crate::provider::desktop_tool_schemas(true)
            .into_iter()
            .filter(|(name, _, _)| {
                matches!(
                    name.as_str(),
                    "desktop_observe" | "desktop_act" | "desktop_input" | "desktop_launch_app"
                )
            })
            .collect()
    }

    fn browser_model_workflow_prompt(session_id: &str) -> String {
        format!(
            r#"Work only in managed session {session_id}. Use only desktop_launch_app, desktop_observe, desktop_act, and desktop_input. First list apps and launch the listed Managed Chromium (Glass acceptance) entry; launch is unverified, so observe the visible browser window before interacting. Navigate to the public Rust Book homepage only with Control+L, type https://doc.rust-lang.org/book/, and press Enter. Never type a chapter or section URL directly. After each navigation, query `Chromium address`; continue only when the observation is complete and unambiguous and exactly one recognized URL value matches the expected page. Verify the page heading with a separate focused query; do not infer a URL from a title. Keep the latest matching browser windowId when available. Use focused queries and one target per action. For a link, call desktop_act click only when that exact fresh node's actions includes click. Otherwise, do not try desktop_act: reobserve the exact link and use desktop_input pointer-click only with its fresh, unique, complete, unambiguous, onscreen pointerTarget and normalized x/y in the same browser window. After a stale error, discard all prior revisions and targets and reobserve before another action. Never reuse a target after the UI changes.

The homepage table of contents starts collapsed. Query `Chromium Toggle Table of Contents label`; click only a fresh result with pointerFallback:true, onscreen:true, queryAmbiguous:false, and truncated:false. Then follow the observed `Understanding Ownership` link and verify its address and heading. Follow the observed `References and Borrowing` link and verify its address and heading. On that References page, observe the exact `The Slice Type` link. If it is onscreen:false, query the currently visible `References and Borrowing` table-of-contents link and use its fresh pointerTarget only when onscreen:true, queryAmbiguous:false, and truncated:false in the same browser window. Use that pointerTarget's normalized x and y in one `desktop_input` scroll action with deltaY 120 so the TOC pane scrolls. Re-query the exact `The Slice Type` link after every scroll; repeat only when the fresh result changes, at most six steps. Do not guess coordinates or reuse a pointerTarget after the UI changes. If no visible in-pane pointerTarget is available, stop and report that. Stop scrolling if the candidate disappears or does not progress. Focus the fresh visible link and press Control+Enter to open it in a second tab without navigating the References tab away.

        Switch to the second tab with Control+Tab and require a fresh complete, unambiguous focused `Chromium address` observation with the exact `ch04-03-slices.html` URL before continuing. Query the `The Slice Type` heading, then follow only the observed `String slices` link. Verify the `#string-slices` address and heading. Use Alt+ArrowLeft and require the exact slice URL without the fragment; then use Alt+ArrowRight and require the exact fragment URL again. Switch to the first tab with Control+Shift+Tab and require a fresh complete, unambiguous focused `Chromium address` observation with the exact original `ch04-02-references-and-borrowing.html` URL. Two-tab success requires both addresses after their switches. Do not claim tab names if the browser does not expose them; if either URL is not observed after its switch, report that two-tab state is unverified. Target IDs require sessionId/revision from the same fresh observation; use a fresh focused query after every action. Do not use terminal, shell, filesystem, network, CDP, Playwright, browser automation, or another desktop. Report only pages, URLs, and steps observed."#
        )
    }

    fn browser_model_system_prompt() -> &'static str {
        "Use only the exposed managed desktop tools. Act on fresh observations and report only results you observed."
    }

    fn browser_acceptance_provider_error(error: crate::provider::Error) -> crate::provider::Error {
        match error {
            crate::provider::Error::Status(429, _) => crate::provider::Error::Transport(
                "browser acceptance stopped on HTTP 429; provider retries are disabled".into(),
            ),
            error => error,
        }
    }

    struct BrowserAcceptanceProvider<'a>(&'a dyn crate::provider::Provider);

    impl crate::provider::Provider for BrowserAcceptanceProvider<'_> {
        fn rate_card(&self) -> Option<crate::pricing::RateCard> {
            self.0.rate_card()
        }

        fn id(&self) -> &str {
            self.0.id()
        }

        fn model(&self) -> &str {
            self.0.model()
        }

        fn stream(
            &self,
            request: &crate::provider::Request<'_>,
        ) -> Result<Box<dyn Iterator<Item = crate::provider::Event> + '_>, crate::provider::Error>
        {
            self.0
                .stream(request)
                .map_err(browser_acceptance_provider_error)
        }

        fn context_window(&self) -> u32 {
            self.0.context_window()
        }

        fn estimate_tokens(&self, messages: &[glass_mod_api::Message]) -> u32 {
            self.0.estimate_tokens(messages)
        }
    }

    fn run_live_browser_workflow(desktop: &Desktop, root: &Path, session_id: &str) {
        assert_eq!(
            desktop.status()["sessionId"].as_str(),
            Some(session_id),
            "browser workflow must use its own isolated managed desktop"
        );
        let config_path = crate::config::default_path();
        let mut config = if config_path.exists() {
            crate::config::load(&config_path)
                .unwrap_or_else(|_| panic!("Could not load the configured free provider"))
        } else {
            crate::config::Config::default()
        };
        crate::auth::apply(&mut config)
            .unwrap_or_else(|_| panic!("Could not apply the configured provider connection"));
        let endpoint = url::Url::parse(&config.base_url)
            .unwrap_or_else(|_| panic!("The configured free provider endpoint is invalid"));
        assert_eq!(config.provider, "openai");
        assert_eq!(config.model.to_ascii_lowercase(), "kilo-auto/free");
        assert_eq!(endpoint.host_str(), Some("127.0.0.1"));
        assert_eq!(endpoint.port(), Some(20128));
        let key = crate::auth::resolve(&config)
            .unwrap_or_else(|_| panic!("Could not resolve the configured free provider"));
        let mut provider = crate::provider::build(
            &config.provider,
            &config.base_url,
            key,
            &config.model,
            config.adaptive_pacing,
        )
        .unwrap_or_else(|_| panic!("Could not construct the configured free provider"));
        provider.set_session_identity(config.provider_session.as_deref());
        let no_rate_limit_retry = BrowserAcceptanceProvider(provider.as_ref());

        let session_dir = root.join("live-browser-agent-turn");
        std::fs::create_dir_all(&session_dir).unwrap();
        let mut session = crate::session::Session::create(&session_dir).unwrap();
        let browser_binary = std::env::var_os("GLASS_DESKTOP_BROWSER_BINARY")
            .map(PathBuf::from)
            .expect("set GLASS_DESKTOP_BROWSER_BINARY to the managed browser executable")
            .canonicalize()
            .expect("the managed browser executable must exist");
        let (managed_home, browser_profile) = {
            let guard = desktop.session.lock().unwrap();
            let managed_session = guard.as_ref().expect("managed desktop session is active");
            (
                managed_session.directory.join("home"),
                managed_session.directory.join("home/chromium-profile"),
            )
        };
        write_test_browser_entry(&managed_home, &browser_binary, &browser_profile)
            .expect("a private managed Chromium desktop entry should be created");
        session.append(crate::session::Record::User(browser_model_workflow_prompt(
            session_id,
        )));
        let mut state = crate::tools::State::new();
        let mods = Vec::new();
        let mut extensions = crate::ext::Registry::empty();
        let trace = Arc::new(Mutex::new(BrowserAcceptanceTrace::default()));
        let action_trace = Arc::clone(&trace);
        let desktop_ref = desktop;
        let started_at = Instant::now();
        let mut agent = crate::agent::Agent::new(
            &no_rate_limit_retry,
            &mut session,
            &mut state,
            &mods,
            &mut extensions,
            &session_dir,
        )
        .with_prompt(browser_model_system_prompt().to_owned(), None, None)
        .with_limits(8192, None, BROWSER_MODEL_MAX_ROUNDS)
        .with_host_tools(
            live_desktop_tools(),
            Box::new(move |call, _, _| {
                let args = serde_json::from_str::<Value>(&call.arguments).unwrap_or_default();
                let action = args["action"].as_str().unwrap_or_default();
                if (call.name == "desktop_input" && action == "text")
                    || (call.name == "desktop_act" && action == "set_text")
                {
                    action_trace.lock().unwrap().known_deep_link_text_attempted |= args["text"]
                        .as_str()
                        .is_some_and(contains_rust_book_deep_link);
                }
                let route = trace_route_label(&call.name, action);
                {
                    let mut trace = action_trace.lock().unwrap();
                    trace.record_route(route);
                    if call.name == "desktop_input" && action == "key-chord" {
                        let keys = args["keys"]
                            .as_array()
                            .into_iter()
                            .flatten()
                            .filter_map(Value::as_str)
                            .map(ToOwned::to_owned)
                            .collect::<Vec<_>>();
                        let last_verified_url = trace.last_browser_address.clone();
                        trace.record_tab_navigation_chord(&keys, last_verified_url.as_deref());
                    }
                    let may_change_page_or_tab = match call.name.as_str() {
                        "desktop_act" => action == "click",
                        "desktop_input" => {
                            matches!(action, "pointer-click" | "key-chord" | "key-tap")
                        }
                        "desktop_launch_app" => true,
                        _ => false,
                    };
                    if may_change_page_or_tab {
                        trace.invalidate_browser_address();
                    }
                }
                let result = match call.name.as_str() {
                    "desktop_observe" => desktop_ref
                        .observe_accessibility_scoped(
                            args["sessionId"].as_str(),
                            args["query"].as_str(),
                            args["windowId"].as_str(),
                        )
                        .map(|value| {
                            let active_app = value["focusedWindow"]["application"]
                                .as_str()
                                .map(str::to_ascii_lowercase)
                                .unwrap_or_default();
                            let focused_name = value["focusedWindow"]["name"]
                                .as_str()
                                .unwrap_or_default()
                                .to_owned();
                            let focused_title = safe_browser_trace_title(&focused_name);
                            let complete_observation =
                                value["truncated"] == false && value["queryAmbiguous"] == false;
                            let browser_observation =
                                complete_observation && is_browser_application(&active_app);
                            let mut trace = action_trace.lock().unwrap();
                            trace.observations += 1;
                            if browser_observation {
                                trace.browser_seen = true;
                                if let Some(title) = focused_title {
                                    BrowserAcceptanceTrace::record_unique(
                                        &mut trace.window_names,
                                        title.to_owned(),
                                    );
                                }
                                let title = focused_name.to_ascii_lowercase();
                                trace.home_seen |= title.contains("the rust programming language");
                                trace.ownership_seen |= title.contains("understanding ownership");
                                trace.references_seen |= title.contains("references and borrowing");
                                trace.slice_page_seen |= title.contains("the slice type");
                            }
                            if let Some(nodes) = value["nodes"].as_array() {
                                let mut current_urls = Vec::new();
                                for node in nodes {
                                    let name = node["name"].as_str().unwrap_or_default();
                                    let value_text = node["value"].as_str().unwrap_or_default();
                                    let text = format!("{name} {value_text}").to_ascii_lowercase();
                                    let role = node["role"].as_str().unwrap_or_default();
                                    if browser_observation {
                                        trace.home_seen |=
                                            text.contains("the rust programming language");
                                        trace.ownership_seen |=
                                            text.contains("understanding ownership");
                                        trace.references_seen |=
                                            text.contains("references and borrowing");
                                        trace.slices_seen |= node["role"] == "heading"
                                            && (text.contains("the slice type")
                                                || text.contains("string slices"));
                                    }
                                    if browser_observation
                                        && matches!(role, "combo box" | "text entry" | "text box")
                                        && ["address", "search"]
                                            .iter()
                                            .any(|part| name.to_ascii_lowercase().contains(part))
                                        && !value_text.is_empty()
                                        && let Some(observed_url) = safe_rust_book_url(value_text)
                                        && node["owningWindow"]["application"]
                                            .as_str()
                                            .is_some_and(is_browser_application)
                                        && node["owningWindow"]["name"]
                                            .as_str()
                                            .and_then(safe_browser_trace_title)
                                            == focused_title
                                        && current_urls.len() < MAX_BROWSER_ACCEPTANCE_VALUES
                                    {
                                        current_urls.push(observed_url.clone());
                                    }
                                }
                                if browser_observation
                                    && current_urls.len() == 1
                                    && let Some(observed_url) = current_urls.pop()
                                    && let Some(window_title) = focused_title
                                {
                                    if trace.page_sequence.len() < MAX_BROWSER_ACCEPTANCE_ROUTES {
                                        trace
                                            .page_sequence
                                            .push((window_title.to_owned(), observed_url.clone()));
                                    }
                                    trace.home_seen |= observed_url
                                        == "https://doc.rust-lang.org/book/"
                                        || observed_url == "https://doc.rust-lang.org/book";
                                    trace.ownership_seen |=
                                        observed_url.contains("ch04-00-understanding-ownership");
                                    trace.references_seen |=
                                        observed_url.contains("ch04-02-references-and-borrowing");
                                    trace.slice_page_seen |=
                                        observed_url.contains("ch04-03-slices");
                                    BrowserAcceptanceTrace::record_unique(
                                        &mut trace.url_values,
                                        observed_url.clone(),
                                    );
                                    if args["query"].as_str() == Some("Chromium address")
                                        && args["windowId"].is_null()
                                    {
                                        trace.record_tab_address(&observed_url);
                                    }
                                }
                                if let Some(url) = trace.url_values.last()
                                    && url.contains("ch04-03-slices")
                                {
                                    trace.slice_page_seen = true;
                                }
                            }
                            value.to_string()
                        }),
                    "desktop_act" => desktop_ref
                        .act_accessibility(&args)
                        .map(|value| value.to_string()),
                    "desktop_launch_app" => {
                        desktop_ref.launch_app(&args).map(|value| value.to_string())
                    }
                    "desktop_input" => desktop_ref
                        .input(Lease::Agent, &args)
                        .map(|value| value.to_string())
                        .map_err(|error| error.message().to_owned()),
                    _ => Err("the test host exposes only managed desktop tools".to_owned()),
                };
                if let Err(error) = &result {
                    let mut trace = action_trace.lock().unwrap();
                    trace.record_tool_error(&call.name, error);
                }
                crate::agent::HostToolOutcome::plain(match result {
                    Ok(output) => crate::tools::Outcome::ok(output),
                    Err(error) => crate::tools::Outcome::err(error),
                })
            }),
        );
        let turn = agent.run_turn(|_| {});
        if let Err(error) = &turn {
            let trace = trace.lock().unwrap();
            let error_category = provider_error_category(error);
            let report = trace.report("provider_error", false, started_at.elapsed().as_millis());
            let trace_file = match persist_browser_acceptance_trace(&report) {
                Ok(path) => json!(path.display().to_string()),
                Err(code) => json!({"persisted":false,"failureCode":code}),
            };
            eprintln!(
                "GLASS_DESKTOP_BROWSER_MODEL_FAILURE {}",
                json!({
                    "providerErrorCategory": error_category,
                    "traceFile": trace_file,
                    "trace": report
                })
            );
            panic!("configured free-model browser task must finish");
        }
        let (output, stop) = turn.unwrap();
        let trace = trace.lock().unwrap();
        let acceptance_failure = browser_workflow_acceptance_failure(&trace, &output.text, &stop);
        let report = trace.report(
            acceptance_failure.unwrap_or("accepted"),
            acceptance_failure.is_none(),
            started_at.elapsed().as_millis(),
        );
        let trace_file = match persist_browser_acceptance_trace(&report) {
            Ok(path) => json!(path.display().to_string()),
            Err(code) => json!({"persisted":false,"failureCode":code}),
        };
        eprintln!(
            "GLASS_DESKTOP_BROWSER_MODEL_TRACE {}",
            json!({"traceFile":trace_file,"trace":report})
        );
        assert!(
            acceptance_failure.is_none(),
            "browser workflow acceptance failed: {}",
            acceptance_failure.unwrap_or("unknown")
        );
        eprintln!(
            "GLASS_DESKTOP_BROWSER_MODEL_WORKFLOW {}",
            json!({
                "provider": config.provider,
                "model": config.model,
                "endpointHost": endpoint.host_str(),
                "endpointPort": endpoint.port(),
            "toolCalls": trace.tool_calls,
                "observations": trace.observations,
                "toolErrors": trace.errors,
                "elapsedMs": started_at.elapsed().as_millis(),
                "routes": trace.routes,
                "windowNames": trace.window_names,
                "twoTabNavigationVerified": trace.two_tab_navigation_seen,
                "observedUrls": trace.url_values,
                "pageSequence": trace.page_sequence,
                "homeSeen": trace.home_seen,
                "ownershipSeen": trace.ownership_seen,
                "referencesSeen": trace.references_seen,
                "slicesSeen": trace.slices_seen
            })
        );
        drop(trace);
        drop(agent);
        drop(extensions);
        drop(session);
        std::fs::remove_dir_all(session_dir).unwrap();
    }

    fn write_test_browser_entry(home: &Path, binary: &Path, profile: &Path) -> std::io::Result<()> {
        use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};

        let applications = home.join(".local/share/applications");
        std::fs::create_dir_all(&applications)?;
        std::fs::set_permissions(&applications, std::fs::Permissions::from_mode(0o700))?;
        std::fs::create_dir(profile)?;
        std::fs::set_permissions(profile, std::fs::Permissions::from_mode(0o700))?;
        for path in [binary, profile] {
            if !path.is_absolute()
                || path.to_string_lossy().chars().any(|character| {
                    !(character.is_ascii_alphanumeric() || "/._-".contains(character))
                })
            {
                return Err(std::io::Error::new(
                    std::io::ErrorKind::InvalidInput,
                    "browser test paths must be absolute and desktop-entry safe",
                ));
            }
        }
        use std::io::Write;
        let mut entry = std::fs::OpenOptions::new();
        entry
            .write(true)
            .create_new(true)
            .mode(0o600)
            .custom_flags(libc::O_NOFOLLOW | libc::O_CLOEXEC);
        writeln!(
            entry.open(applications.join("glass-managed-browser.desktop"))?,
            "[Desktop Entry]\nType=Application\nName=Managed Chromium (Glass acceptance)\nExec=/usr/bin/env ACCESSIBILITY_ENABLED=1 {} --user-data-dir={} --no-first-run --no-default-browser-check --password-store=basic --force-renderer-accessibility=complete\nStartupWMClass=chrome\nTerminal=false\nNoDisplay=false\n",
            binary.display(),
            profile.display()
        )
    }

    fn run_live_mousepad_workflow(
        desktop: &Desktop,
        root: &Path,
        session_id: &str,
        workspace: &Path,
    ) {
        let config_path = crate::config::default_path();
        let mut config = if config_path.exists() {
            crate::config::load(&config_path)
                .unwrap_or_else(|_| panic!("Could not load the configured free provider"))
        } else {
            crate::config::Config::default()
        };
        crate::auth::apply(&mut config)
            .unwrap_or_else(|_| panic!("Could not apply the configured provider connection"));
        let endpoint = url::Url::parse(&config.base_url)
            .unwrap_or_else(|_| panic!("The configured free provider endpoint is invalid"));
        assert_eq!(
            config.provider, "openai",
            "the guarded test expects the configured OpenAI-compatible free provider"
        );
        assert_eq!(
            config.model.to_ascii_lowercase(),
            "kilo-auto/free",
            "the live acceptance test only calls the configured free model"
        );
        assert_eq!(
            endpoint.host_str(),
            Some("127.0.0.1"),
            "the live acceptance test will only call the local provider proxy"
        );
        assert_eq!(
            endpoint.port(),
            Some(20128),
            "the live acceptance test only calls the local free-provider proxy"
        );
        let key = crate::auth::resolve(&config)
            .unwrap_or_else(|_| panic!("Could not resolve the configured free provider"));
        let mut provider = crate::provider::build(
            &config.provider,
            &config.base_url,
            key,
            &config.model,
            config.adaptive_pacing,
        )
        .unwrap_or_else(|_| panic!("Could not construct the configured free provider"));
        provider.set_session_identity(config.provider_session.as_deref());

        let note_path = workspace.join("agent-workflow-notes.txt");
        let note_contents =
            "Shared desktop note\nCafé, 東京, and collaborative control.\nVerified in Mousepad.\n";
        let session_dir = root.join("live-mousepad-agent-turn");
        std::fs::create_dir_all(&session_dir).unwrap();
        let mut session = crate::session::Session::create(&session_dir).unwrap();
        session.append(crate::session::Record::User(format!(
            "This is a bounded desktop task in your private workspace `{}`. Open Mousepad through the visible XFCE application UI, create a note with exactly these three lines (including the final newline):\n```text\n{note_contents}```\nSave it as `agent-workflow-notes.txt` in that workspace. Then open Thunar through the visible UI, navigate to and reopen that file from Thunar, and verify that the note is visible in the opened editor. Use only desktop_status, desktop_observe, desktop_act, and desktop_input. Never use shell, filesystem tools, network tools, CDP, Playwright, browser-specific semantic tools, or another desktop. For shortcuts such as Alt+F2, Ctrl+S, and Ctrl+L, use desktop_input with action `key-chord` and ordered keys, for example `keys:[\"Alt\",\"F2\"]`; use `key-tap` for one key. Do not use `key` for a chord: that action is a held-key down/up event and requires `pressed`. Target IDs are tied to the exact observation revision; refresh after actions and after a rejected stale or lease-blocked action. A brief simulated human-control handoff may reject one input; continue only after the lease is returned and you have a fresh observation. Finish with a brief completion report."
            , workspace.display()
        )));
        let mut state = crate::tools::State::new();
        let mods = Vec::new();
        let mut extensions = crate::ext::Registry::empty();
        let desktop_ref = desktop;
        #[derive(Default)]
        struct Trace {
            routes: Vec<String>,
            observations: usize,
            errors: usize,
            mousepad_focused: bool,
            interruption_armed: bool,
            lease_blocked: bool,
            lease_resumed: bool,
            observed_after_resume: bool,
            successful_action_after_resume: bool,
            thunar_window_seen: bool,
            file_name_seen: bool,
            note_text_seen: bool,
        }
        let trace = Arc::new(Mutex::new(Trace::default()));
        let action_trace = Arc::clone(&trace);
        let model_started = Instant::now();
        let expected_filename = note_path
            .file_name()
            .and_then(|name| name.to_str())
            .unwrap_or("agent-workflow-notes.txt")
            .to_owned();
        let expected_note_fragment = "Café, 東京, and collaborative control.".to_owned();
        let mut agent = crate::agent::Agent::new(
            provider.as_ref(),
            &mut session,
            &mut state,
            &mods,
            &mut extensions,
            &session_dir,
        )
        .with_prompt(
            format!(
                "You are sharing only test-owned isolated desktop session `{session_id}` with the human. Use only desktop_observe, desktop_act, and desktop_input. Open Mousepad with the visible XFCE Run Program dialog: use key-chord Alt+F2, type `mousepad`, then key-tap Enter. Type the exact requested three-line UTF-8 note into Mousepad, open Save As with Ctrl+Shift+S, and save to `{}`/agent-workflow-notes.txt. Query `Mousepad text` to inspect its compact active window and editable text box; use the Save button target when available. Then launch Thunar via Alt+F2, use Ctrl+L to enter `{}`, and open the saved file from the file manager with its visible row plus Enter. Verify the reopened note by calling desktop_observe with query `Mousepad text` and checking the bounded editor text value. Do not launch apps through shell. For shortcuts, use desktop_input action `key-chord` with ordered keys (for example [\"Alt\",\"F2\"]); use `key-tap` for one key. Never send a chord as `key`. Refresh revision-bound target IDs after acts. If the human-control lease blocks an action, re-observe after it returns and continue. Do not use any file, shell, web, or other desktop tool.",
                workspace.display(), workspace.display()
            ),
            None,
            None,
        )
        .with_limits(8192, None, 64)
        .with_host_tools(
            live_desktop_tools(),
            Box::new(move |call, _, _| {
                let args = serde_json::from_str::<Value>(&call.arguments).unwrap_or_default();
                let action_name = args["action"].as_str().unwrap_or_default();
                let is_mutation = matches!(
                    call.name.as_str(),
                    "desktop_act" | "desktop_input" | "desktop_launch_app"
                );
                let intercept = {
                    let mut trace = action_trace.lock().unwrap();
                    trace.routes.push(if action_name.is_empty() {
                        call.name.clone()
                    } else {
                        format!("{}:{action_name}", call.name)
                    });
                    trace.interruption_armed && !trace.lease_blocked && is_mutation
                };
                if intercept {
                    desktop_ref.set_lease("take-control").unwrap();
                    thread::sleep(Duration::from_millis(200));
                    action_trace.lock().unwrap().lease_blocked = true;
                }
                let result = match call.name.as_str() {
                    "desktop_status" => Ok(desktop_ref.status().to_string()),
                    "desktop_observe" => desktop_ref.observe_accessibility(
                        args["sessionId"].as_str(),
                        args["query"].as_str(),
                    ).map(|value| {
                        let active_app = value["focusedWindow"]["application"]
                            .as_str()
                            .map(str::to_ascii_lowercase)
                            .or_else(|| {
                                value["nodes"].as_array()?.iter().find_map(|node| {
                                    let active = node["role"] == "frame"
                                        && node["states"]
                                            .as_array()?
                                            .iter()
                                            .any(|state| state == "active");
                                    active.then(|| {
                                        node["application"]
                                            .as_str()
                                            .unwrap_or_default()
                                            .to_ascii_lowercase()
                                    })
                                })
                            })
                            .unwrap_or_default();
                        let focused_window_name = value["focusedWindow"]["name"]
                            .as_str()
                            .unwrap_or_default()
                            .to_owned();
                        let mut trace = action_trace.lock().unwrap();
                        trace.observations += 1;
                        if active_app.contains("mousepad") {
                            trace.mousepad_focused = true;
                            trace.interruption_armed = !trace.lease_blocked;
                        }
                        if trace.lease_resumed {
                            trace.observed_after_resume = true;
                        }
                        if active_app.contains("thunar") {
                            trace.thunar_window_seen = true;
                        }
                        if value["nodes"].as_array().is_some_and(|nodes| nodes.iter().any(|node| {
                            node["name"].as_str().is_some_and(|name| name.contains(&expected_filename))
                        })) {
                            trace.file_name_seen = true;
                        }
                        if active_app.contains("mousepad")
                            && trace.thunar_window_seen
                            && trace.file_name_seen
                            && focused_window_name.contains(&expected_filename)
                            && value["nodes"].as_array().is_some_and(|nodes| nodes.iter().any(|node| {
                                node["value"].as_str().is_some_and(|text| text.contains(&expected_note_fragment))
                            }))
                        {
                            trace.note_text_seen = true;
                        }
                        value.to_string()
                    }),
                    "desktop_act" => desktop_ref
                        .act_accessibility(&args)
                        .map(|value| value.to_string()),
                    "desktop_input" => desktop_ref
                        .input(Lease::Agent, &args)
                        .map(|value| value.to_string())
                        .map_err(|error| error.message().to_owned()),
                    _ => Err("the test host exposes only managed desktop tools".to_owned()),
                };
                if intercept {
                    let error = result
                        .as_ref()
                        .err()
                        .cloned()
                        .unwrap_or_else(|| "lease handoff failed to block the action".to_owned());
                    if !error.contains("held by the other participant") {
                        let _ = desktop_ref.set_lease("return-to-agent");
                        return crate::agent::HostToolOutcome::plain(crate::tools::Outcome::err(error));
                    }
                    desktop_ref.set_lease("return-to-agent").unwrap();
                    action_trace.lock().unwrap().lease_resumed = true;
                    return crate::agent::HostToolOutcome::plain(crate::tools::Outcome::err(error));
                }
                if result.is_err() {
                    let mut trace = action_trace.lock().unwrap();
                    trace.errors += 1;
                } else if is_mutation && action_trace.lock().unwrap().lease_resumed {
                    action_trace.lock().unwrap().successful_action_after_resume = true;
                }
                crate::agent::HostToolOutcome::plain(match result {
                    Ok(output) => crate::tools::Outcome::ok(output),
                    Err(error) => crate::tools::Outcome::err(error),
                })
            }),
        );
        let started_at = Instant::now();
        let turn = agent.run_turn(|_| {});
        assert!(
            turn.is_ok(),
            "the configured free model turn should complete"
        );
        let (output, stop) = turn.unwrap();
        assert_eq!(stop, crate::agent::Stop::Finished);
        assert!(
            !output.text.trim().is_empty(),
            "model should report completion"
        );
        let saved = std::fs::read_to_string(&note_path)
            .unwrap_or_else(|error| panic!("GUI workflow did not create the note: {error}"));
        assert_eq!(
            saved, note_contents,
            "the GUI-saved UTF-8 note must match exactly"
        );
        let trace = trace.lock().unwrap();
        assert!(
            trace
                .routes
                .iter()
                .all(|route| route.starts_with("desktop_"))
        );
        assert!(
            trace.mousepad_focused,
            "the model should open focused Mousepad"
        );
        assert!(
            trace.lease_blocked && trace.lease_resumed,
            "the human lease handoff should block and resume input"
        );
        assert!(
            trace.observed_after_resume,
            "the model should refresh its snapshot after lease return"
        );
        assert!(
            trace.successful_action_after_resume,
            "the model should continue after lease return"
        );
        assert!(
            trace.thunar_window_seen,
            "the model should open the saved file through Thunar"
        );
        assert!(
            trace.file_name_seen,
            "the model should observe the saved filename in the UI"
        );
        assert!(
            trace.note_text_seen,
            "the model should observe the reopened note contents"
        );
        eprintln!(
            "GLASS_DESKTOP_MODEL_WORKFLOW {}",
            json!({
                "provider": config.provider,
                "model": config.model,
                "endpointHost": endpoint.host_str(),
                "endpointPort": endpoint.port(),
                "toolCalls": trace.routes.len(),
                "observations": trace.observations,
                "toolErrors": trace.errors,
                "elapsedMs": started_at.elapsed().as_millis(),
                "setupAndTurnMs": model_started.elapsed().as_millis(),
                "humanLeaseBlocked": trace.lease_blocked,
                "humanLeaseResumed": trace.lease_resumed,
                "routes": trace.routes,
                "savedBytes": saved.len(),
                "savedLines": saved.lines().count(),
                "focusedMousepad": trace.mousepad_focused,
                "thunarSeen": trace.thunar_window_seen,
                "fileNameSeen": trace.file_name_seen,
                "reopenedTextSeen": trace.note_text_seen
            })
        );
        drop(trace);
        drop(agent);
        drop(extensions);
        drop(session);
        std::fs::remove_dir_all(session_dir).unwrap();
    }

    fn run_accessibility_agent_turn(
        desktop: &Desktop,
        root: &Path,
        session_id: &str,
        expected_value: &str,
    ) -> String {
        #[derive(Default)]
        struct AccessState {
            observations: Vec<Value>,
            errors: Vec<String>,
            actions: Vec<String>,
        }

        struct AccessibilityTurnProvider {
            turn: AtomicUsize,
            state: Arc<Mutex<AccessState>>,
            session_id: String,
            expected_value: String,
        }

        impl crate::provider::Provider for AccessibilityTurnProvider {
            fn id(&self) -> &str {
                "offline-accessibility-turn"
            }

            fn stream(
                &self,
                request: &crate::provider::Request<'_>,
            ) -> Result<Box<dyn Iterator<Item = crate::provider::Event> + '_>, crate::provider::Error>
            {
                let event = match self.turn.fetch_add(1, Ordering::SeqCst) {
                    0 => {
                        for tool in ["desktop_observe", "desktop_act"] {
                            assert!(request.tools.iter().any(|(name, _, _)| name == tool));
                        }
                        crate::provider::Event::ToolCall {
                            id: "search-save-control".into(),
                            name: "desktop_observe".into(),
                            arguments: json!({"sessionId": self.session_id,"query":"Zenity Save"})
                                .to_string(),
                        }
                    }
                    1 => {
                        let state = self.state.lock().unwrap();
                        let target_snapshot = state.observations.last().ok_or_else(|| {
                            crate::provider::Error::Config("desktop_observe did not run".into())
                        })?;
                        assert!(
                            test_target(target_snapshot, |node| node["name"] == "Save")["targetId"]
                                .is_string()
                        );
                        crate::provider::Event::ToolCall {
                            id: "refresh-full-snapshot".into(),
                            name: "desktop_observe".into(),
                            arguments: json!({"sessionId": self.session_id,"query":"Zenity text"})
                                .to_string(),
                        }
                    }
                    2 => {
                        let state = self.state.lock().unwrap();
                        let stale = state.observations.first().ok_or_else(|| {
                            crate::provider::Error::Config("initial query did not run".into())
                        })?;
                        let target = test_target(stale, |node| node["name"] == "Save");
                        crate::provider::Event::ToolCall {
                            id: "deliberately-reuse-stale-target".into(),
                            name: "desktop_act".into(),
                            arguments: json!({
                                "sessionId": stale["sessionId"],
                                "revision": stale["revision"],
                                "targetId": target["targetId"],
                                "action": "click",
                            })
                            .to_string(),
                        }
                    }
                    3 => {
                        let state = self.state.lock().unwrap();
                        assert!(
                            state
                                .errors
                                .last()
                                .is_some_and(|error| error.contains("stale"))
                        );
                        crate::provider::Event::ToolCall {
                            id: "recover-with-fresh-observation".into(),
                            name: "desktop_observe".into(),
                            arguments: json!({"sessionId": self.session_id,"query":"Zenity text"})
                                .to_string(),
                        }
                    }
                    4 => {
                        let state = self.state.lock().unwrap();
                        let snapshot = state.observations.last().ok_or_else(|| {
                            crate::provider::Error::Config("fresh observation did not run".into())
                        })?;
                        let field = test_target(snapshot, |node| node["value"].is_string());
                        crate::provider::Event::ToolCall {
                            id: "enter-requested-value".into(),
                            name: "desktop_act".into(),
                            arguments: json!({
                                "sessionId": snapshot["sessionId"],
                                "revision": snapshot["revision"],
                                "targetId": field["targetId"],
                                "action": "set_text",
                                "text": self.expected_value,
                            })
                            .to_string(),
                        }
                    }
                    5 => {
                        let state = self.state.lock().unwrap();
                        assert!(state.actions.iter().any(|action| action == "set_text"));
                        crate::provider::Event::ToolCall {
                            id: "refresh-save-control".into(),
                            name: "desktop_observe".into(),
                            arguments: json!({"sessionId": self.session_id,"query":"Zenity Save"})
                                .to_string(),
                        }
                    }
                    6 => {
                        let state = self.state.lock().unwrap();
                        let snapshot = state.observations.last().ok_or_else(|| {
                            crate::provider::Error::Config("save query did not run".into())
                        })?;
                        let save = test_target(snapshot, |node| node["name"] == "Save");
                        crate::provider::Event::ToolCall {
                            id: "save-entered-value".into(),
                            name: "desktop_act".into(),
                            arguments: json!({
                                "sessionId": snapshot["sessionId"],
                                "revision": snapshot["revision"],
                                "targetId": save["targetId"],
                                "action": "click",
                            })
                            .to_string(),
                        }
                    }
                    _ => {
                        let state = self.state.lock().unwrap();
                        assert!(state.actions.iter().any(|action| action == "set_text"));
                        assert!(state.actions.iter().any(|action| action == "click"));
                        crate::provider::Event::Text(
                            "Saved the requested value using the accessible Save control.".into(),
                        )
                    }
                };
                Ok(Box::new(
                    vec![event, crate::provider::Event::Done].into_iter(),
                ))
            }

            fn context_window(&self) -> u32 {
                200_000
            }
        }

        let session_dir = root.join("agent-tool-turn");
        std::fs::create_dir_all(&session_dir).unwrap();
        let state = Arc::new(Mutex::new(AccessState::default()));
        let provider = AccessibilityTurnProvider {
            turn: AtomicUsize::new(0),
            state: state.clone(),
            session_id: session_id.to_owned(),
            expected_value: expected_value.to_owned(),
        };
        let mut session = crate::session::Session::create(&session_dir).unwrap();
        session.append(crate::session::Record::User(format!(
            "In the isolated dialog, replace the field with exactly `{expected_value}`, activate Save, and verify the dialog closes."
        )));
        let mut tool_state = crate::tools::State::new();
        let mods = Vec::new();
        let mut extensions = crate::ext::Registry::empty();
        let desktop_ref = desktop;
        let desktop_tools = test_accessibility_tools();
        let mut agent = crate::agent::Agent::new(
            &provider,
            &mut session,
            &mut tool_state,
            &mods,
            &mut extensions,
            &session_dir,
        )
        .with_prompt(accessibility_test_prompt(session_id), None, None)
        .with_host_tools(
            desktop_tools,
            Box::new(move |call, _, _| {
                let args = serde_json::from_str::<Value>(&call.arguments).unwrap();
                let result = match call.name.as_str() {
                    "desktop_observe" => desktop_ref
                        .observe_accessibility(args["sessionId"].as_str(), args["query"].as_str())
                        .map(|value| {
                            let mut access_state = state.lock().unwrap();
                            access_state.observations.push(value.clone());
                            value.to_string()
                        }),
                    "desktop_act" => {
                        let action = args["action"].as_str().unwrap_or("unknown").to_owned();
                        let result = desktop_ref.act_accessibility(&args);
                        let mut access_state = state.lock().unwrap();
                        match result {
                            Ok(value) => {
                                access_state.actions.push(action);
                                if let Some(observation) = value.get("observation") {
                                    access_state.observations.push(observation.clone());
                                }
                                Ok(value.to_string())
                            }
                            Err(error) => {
                                access_state.errors.push(error.clone());
                                Err(error)
                            }
                        }
                    }
                    _ => Err(format!("unexpected host tool {}", call.name)),
                };
                crate::agent::HostToolOutcome::plain(match result {
                    Ok(output) => crate::tools::Outcome::ok(output),
                    Err(error) => crate::tools::Outcome::err(error),
                })
            }),
        );
        let (output, stop) = agent.run_turn(|_| {}).unwrap();
        assert_eq!(stop, crate::agent::Stop::Finished);
        assert_eq!(provider.turn.load(Ordering::SeqCst), 8);
        drop(agent);
        drop(extensions);
        drop(session);
        std::fs::remove_dir_all(session_dir).unwrap();
        output.text
    }
}
