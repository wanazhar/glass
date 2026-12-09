#![cfg(unix)]

//! End-to-end PTY interaction tests for the Glass Dev TUI.
//!
//! Opt-in like the browser smoke test: run with `GLASS_E2E=1`. These tests
//! drive the Cargo-built binary in a pseudo-terminal at real sizes and
//! assert on rendered output, closing the gap between unit-render tests
//! and interactive behavior (key handling in every mode, menus, composer,
//! action menus, recovery, and quit conventions).

use sha2::Digest;
use std::io::{Read, Write};
use std::os::fd::AsRawFd;
use std::os::fd::FromRawFd;
use std::os::unix::fs::PermissionsExt;
use std::os::unix::process::CommandExt;
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

struct LocalHttpFixture {
    url: String,
    stop: std::sync::mpsc::Sender<()>,
    thread: Option<std::thread::JoinHandle<()>>,
}

impl LocalHttpFixture {
    fn start() -> Self {
        use std::net::TcpListener;

        let listener = TcpListener::bind(("127.0.0.1", 0)).expect("bind local browser fixture");
        listener
            .set_nonblocking(true)
            .expect("set fixture nonblocking");
        let address = listener.local_addr().expect("read fixture address");
        let (stop, stopped) = std::sync::mpsc::channel();
        let body =
            b"<!doctype html><title>Glass Native Fixture</title><main>native-fixture-7e41</main><a href=\"/clicked\">Open fixture link</a>";
        let thread = std::thread::spawn(move || {
            while stopped.try_recv().is_err() {
                match listener.accept() {
                    Ok((mut stream, _)) => {
                        let mut request = [0_u8; 2048];
                        let request_len = stream.read(&mut request).unwrap_or_default();
                        let request = String::from_utf8_lossy(&request[..request_len]);
                        let request_path = request.lines().next().unwrap_or_default();
                        let response_body: Vec<u8> = if request_path.contains("/oversized") {
                            let oversized_css = (0..4097)
                                .map(|index| format!(".rule-{index} {{ color: red; }}"))
                                .collect::<String>();
                            format!("<!doctype html><title>Oversized Fixture</title><style>{oversized_css}</style><main>oversized-css-4097</main>").into_bytes()
                        } else if request_path.contains("/clicked") {
                            b"<!doctype html><title>Clicked Fixture</title><main>native-clicked-91af</main>".to_vec()
                        } else {
                            body.to_vec()
                        };
                        let response = format!(
                            "HTTP/1.1 200 OK\r\nContent-Type: text/html; charset=utf-8\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                            response_body.len()
                        );
                        let _ = stream.write_all(response.as_bytes());
                        let _ = stream.write_all(&response_body);
                        let _ = stream.flush();
                    }
                    Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {
                        std::thread::sleep(Duration::from_millis(10));
                    }
                    Err(_) => break,
                }
            }
        });
        Self {
            url: format!("http://{address}/fixture.html"),
            stop,
            thread: Some(thread),
        }
    }
}

impl Drop for LocalHttpFixture {
    fn drop(&mut self) {
        let _ = self.stop.send(());
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

static NEXT_ROOT: AtomicU64 = AtomicU64::new(0);

const LIVE_CORE_TRACE_WRAPPER_SOURCE: &str = r#"import hashlib
import json
import os
import select
import subprocess
import sys
import time

binary, trace_path, pid_path = BINARY, TRACE_PATH, PID_PATH
arguments = sys.argv[1:]
if arguments == ["--version"]:
    os.execv(binary, [binary, *arguments])

if DIAGNOSTIC_PATH:
    os.environ["GLASS_RUNTIME_DIAGNOSTIC_TRACE"] = DIAGNOSTIC_PATH
child = subprocess.Popen(
    [binary, *arguments], stdin=subprocess.PIPE, stdout=subprocess.PIPE
)
with open(pid_path, "w", encoding="utf-8") as pid_file:
    pid_file.write(f"{child.pid}\n")
trace_started = time.monotonic()
trace_sequence = 0

def trace(direction, frame):
    global trace_sequence
    trace_sequence += 1
    record = {"direction": direction}
    record["process_id"] = child.pid
    record["sequence"] = trace_sequence
    record["elapsed_ms"] = int((time.monotonic() - trace_started) * 1000)
    request_id = frame.get("id")
    if request_id is not None:
        record["id_sha256"] = hashlib.sha256(str(request_id).encode()).hexdigest()
    method = frame.get("method")
    if method in ("turn/prompt", "turn/followUp", "session/hello", "session/state"):
        record["method"] = method
    if method == "runtime/event":
        event_type = frame.get("params", {}).get("type")
        record["event_type"] = event_type if event_type in {
            "turn_start", "text", "reasoning", "tool_start", "tool_end",
            "tool_cancel", "tool_progress", "usage", "waiting", "compacted",
            "steered", "queued", "notice", "error", "settled"
        } else "unknown"
        data = frame.get("params", {}).get("data", {})
        if event_type in ("tool_start", "tool_end") and isinstance(data, dict):
            call_id = data.get("callId")
            name = data.get("name") or tool_names.get(call_id)
            if isinstance(name, str):
                record["tool_name"] = "".join(ch for ch in name if ch.isprintable())[:120]
                if event_type == "tool_start" and isinstance(call_id, str):
                    tool_names[call_id] = name
        if event_type == "tool_end" and isinstance(data, dict):
            is_error = data.get("isError")
            if isinstance(is_error, bool):
                record["tool_error"] = is_error
    if "error" in frame:
        error = frame["error"]
        data = error.get("data", {}) if isinstance(error, dict) else {}
        kind = data.get("kind") if isinstance(data, dict) else None
        code = error.get("code") if isinstance(error, dict) else None
        record["error_code"] = code if type(code) is int else "unknown"
        record["error_kind"] = kind if kind in {
            "authentication", "provider", "protocol", "unsupported_method",
            "invalid_input", "busy", "limit", "operation"
        } else "unknown"
        retryable = data.get("retryable") if isinstance(data, dict) else None
        if isinstance(retryable, bool):
            record["retryable"] = retryable
    with open(trace_path, "a", encoding="utf-8") as trace_file:
        trace_file.write(json.dumps(record, sort_keys=True) + "\n")

source_to_target = {sys.stdin.buffer: child.stdin, child.stdout: sys.stdout.buffer}
open_sources = set(source_to_target)
tool_names = {}
while open_sources:
    readable, _, _ = select.select(list(open_sources), [], [])
    for source in readable:
        line = source.readline()
        if not line:
            open_sources.remove(source)
            if source is sys.stdin.buffer:
                child.stdin.close()
            continue
        try:
            frame = json.loads(line)
        except (json.JSONDecodeError, UnicodeDecodeError):
            frame = None
        if isinstance(frame, dict):
            trace("request" if source is sys.stdin.buffer else "response", frame)
        target = source_to_target[source]
        target.write(line)
        target.flush()
sys.exit(child.wait())
"#;

fn write_live_core_trace_wrapper(
    wrapper: &std::path::Path,
    binary: &std::path::Path,
    trace_path: &std::path::Path,
    pid_path: &std::path::Path,
    diagnostic_path: Option<&std::path::Path>,
) {
    let body = format!(
        "#!/usr/bin/env python3\nBINARY = {}\nTRACE_PATH = {}\nPID_PATH = {}\nDIAGNOSTIC_PATH = {}\n{}\n",
        serde_json::to_string(&binary.to_string_lossy()).unwrap(),
        serde_json::to_string(&trace_path.to_string_lossy()).unwrap(),
        serde_json::to_string(&pid_path.to_string_lossy()).unwrap(),
        diagnostic_path
            .map(|path| serde_json::to_string(&path.to_string_lossy()).unwrap())
            .unwrap_or_else(|| "None".into()),
        LIVE_CORE_TRACE_WRAPPER_SOURCE
    );
    std::fs::write(wrapper, body).unwrap();
    let mut permissions = std::fs::metadata(wrapper).unwrap().permissions();
    permissions.set_mode(0o755);
    std::fs::set_permissions(wrapper, permissions).unwrap();
}

fn preserve_live_core_trace(trace_path: &std::path::Path) {
    let Some(evidence_dir) = std::env::var_os("GLASS_LIVE_TRACE_EVIDENCE_DIR") else {
        return;
    };
    let evidence_dir = std::path::PathBuf::from(evidence_dir);
    std::fs::create_dir_all(&evidence_dir).expect("create live trace evidence directory");
    let mut directory_permissions = std::fs::metadata(&evidence_dir)
        .expect("stat live trace evidence directory")
        .permissions();
    directory_permissions.set_mode(0o700);
    std::fs::set_permissions(&evidence_dir, directory_permissions)
        .expect("restrict live trace evidence directory");
    let file_name = format!("live-provider-core-trace-{}.jsonl", std::process::id());
    let evidence_path = evidence_dir.join(file_name);
    std::fs::copy(trace_path, &evidence_path).expect("preserve sanitized live Core trace");
    let mut file_permissions = std::fs::metadata(&evidence_path)
        .expect("stat sanitized live Core trace")
        .permissions();
    file_permissions.set_mode(0o600);
    std::fs::set_permissions(&evidence_path, file_permissions)
        .expect("restrict sanitized live Core trace");
}

fn runtime_phase_summary(root: &std::path::Path) -> serde_json::Value {
    let mut summaries = Vec::new();
    let Ok(entries) = std::fs::read_dir(root.join(".glass")) else {
        return serde_json::json!({"unavailable": true});
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if !path
            .file_name()
            .and_then(|name| name.to_str())
            .is_some_and(|name| name.starts_with("runtime-trace.") && name.ends_with(".jsonl"))
        {
            continue;
        }
        let Ok(contents) = std::fs::read(&path) else {
            continue;
        };
        let records = contents
            .split(|byte| *byte == b'\n')
            .filter_map(|line| serde_json::from_slice::<serde_json::Value>(line).ok())
            .map(|record| {
                serde_json::json!({
                    "component": record.get("component"),
                    "phase": record.get("phase"),
                    "class": record.get("class"),
                    "elapsedUs": record.get("elapsed_us"),
                })
            })
            .collect::<Vec<_>>();
        summaries.push(serde_json::json!({
            "file": path.file_name().and_then(|name| name.to_str()),
            "records": records,
        }));
    }
    serde_json::json!(summaries)
}

fn preserve_runtime_phase_traces(root: &std::path::Path) {
    let Some(evidence_dir) = std::env::var_os("GLASS_LIVE_TRACE_EVIDENCE_DIR") else {
        return;
    };
    let evidence_dir = std::path::PathBuf::from(evidence_dir);
    let Ok(entries) = std::fs::read_dir(root.join(".glass")) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if !path
            .file_name()
            .and_then(|name| name.to_str())
            .is_some_and(|name| name.starts_with("runtime-trace.") && name.ends_with(".jsonl"))
        {
            continue;
        }
        let Some(name) = path.file_name().and_then(|name| name.to_str()) else {
            continue;
        };
        let destination = evidence_dir.join(format!(
            "live-provider-runtime-{}-{name}",
            std::process::id()
        ));
        if std::fs::copy(&path, &destination).is_ok()
            && let Ok(metadata) = std::fs::metadata(&destination)
        {
            let mut permissions = metadata.permissions();
            permissions.set_mode(0o600);
            let _ = std::fs::set_permissions(destination, permissions);
        }
    }
}

#[test]
fn live_core_trace_wrapper_forwards_frames_and_keeps_trace_sanitized() {
    let root = workspace_root();
    let _cleanup = TemporaryProjectGuard(root.clone());
    let fake_core = root.join("fake-core");
    let wrapper = root.join("core-wrapper");
    let trace_path = root.join("trace.jsonl");
    let pid_path = root.join("core.pid");
    std::fs::write(
        &fake_core,
        r#"#!/usr/bin/env python3
import json
import sys
request = json.loads(sys.stdin.buffer.readline())
sys.stdout.write(json.dumps({
    "jsonrpc": "2.0",
    "id": request["id"],
    "error": {"code": -32000, "message": "private raw provider detail",
              "data": {"kind": "provider", "retryable": True}}
}) + "\n")
sys.stdout.write(json.dumps({
    "jsonrpc": "2.0", "method": "runtime/event",
    "params": {"type": "error", "data": {"message": "private event detail"}}
}) + "\n")
"#,
    )
    .unwrap();
    let mut permissions = std::fs::metadata(&fake_core).unwrap().permissions();
    permissions.set_mode(0o755);
    std::fs::set_permissions(&fake_core, permissions).unwrap();
    write_live_core_trace_wrapper(&wrapper, &fake_core, &trace_path, &pid_path, None);

    let request_id = "private-request-identity";
    let request = serde_json::json!({
        "jsonrpc": "2.0",
        "id": request_id,
        "method": "turn/prompt",
        "params": {"message": "private prompt content"}
    });
    let mut process = Command::new(&wrapper)
        .arg("runtime")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .expect("start trace wrapper fixture");
    process
        .stdin
        .take()
        .unwrap()
        .write_all(format!("{}\n", request).as_bytes())
        .unwrap();
    let output = process.wait_with_output().unwrap();
    assert!(output.status.success());
    let forwarded = String::from_utf8(output.stdout).unwrap();
    assert!(forwarded.contains("private raw provider detail"));
    assert!(forwarded.contains("private event detail"));

    let trace = std::fs::read_to_string(&trace_path).unwrap();
    for private_value in [
        request_id,
        "private prompt content",
        "private raw provider detail",
        "private event detail",
    ] {
        assert!(
            !trace.contains(private_value),
            "trace leaked {private_value}"
        );
    }
    let records = trace
        .lines()
        .map(|line| serde_json::from_str::<serde_json::Value>(line).unwrap())
        .collect::<Vec<_>>();
    let expected_digest = format!("{:x}", sha2::Sha256::digest(request_id.as_bytes()));
    assert_eq!(records[0]["direction"], "request");
    assert_eq!(records[0]["method"], "turn/prompt");
    assert_eq!(records[0]["id_sha256"], expected_digest);
    assert_eq!(records[1]["direction"], "response");
    assert_eq!(records[1]["id_sha256"], expected_digest);
    assert_eq!(records[1]["error_code"], -32000);
    assert_eq!(records[1]["error_kind"], "provider");
    assert_eq!(records[1]["retryable"], true);
    assert_eq!(records[2]["event_type"], "error");
}

struct Session {
    child: Child,
    master: std::fs::File,
    buffer: Vec<u8>,
    terminal: vt100::Parser,
    terminated: bool,
}

struct FixtureChildGuard {
    pid_path: std::path::PathBuf,
    armed: bool,
}

struct TemporaryProjectGuard(std::path::PathBuf);

impl Drop for TemporaryProjectGuard {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn capture_pty_frame(label: &str, cols: u16, rows: u16, buffer: &[u8]) {
    let Some(directory) = std::env::var_os("GLASS_PTY_CAPTURE_DIR") else {
        return;
    };
    let directory = std::path::PathBuf::from(directory);
    std::fs::create_dir_all(&directory).expect("create PTY capture directory");
    std::fs::write(
        directory.join(format!("core-{label}-{cols}x{rows}.ansi")),
        buffer,
    )
    .expect("save Core command PTY frame stream");
}

struct LiveCoreProcessGuard {
    pid_path: std::path::PathBuf,
    binary: std::path::PathBuf,
}

impl LiveCoreProcessGuard {
    fn terminate(&self) {
        let Ok(pid) = std::fs::read_to_string(&self.pid_path) else {
            return;
        };
        let Ok(pid) = pid.trim().parse::<i32>() else {
            return;
        };
        // Only signal the process if it is still the source-built Core binary
        // started by this test. Glass shutdown normally closes its runtime
        // pipe first; this is a bounded cleanup for an orphaned runtime.
        let Ok(executable) = std::fs::canonicalize(format!("/proc/{pid}/exe")) else {
            return;
        };
        if executable == self.binary {
            // SAFETY: the PID marker is private to this test and /proc confirms
            // it still names the source-built Core executable.
            let _ = unsafe { libc::kill(pid, libc::SIGKILL) };
        }
    }
}

impl Drop for LiveCoreProcessGuard {
    fn drop(&mut self) {
        self.terminate();
    }
}

impl FixtureChildGuard {
    fn new(pid_path: std::path::PathBuf) -> Self {
        Self {
            pid_path,
            armed: true,
        }
    }

    fn terminate(&mut self) {
        if !self.armed {
            return;
        }
        self.armed = false;
        let Ok(pid) = std::fs::read_to_string(&self.pid_path) else {
            return;
        };
        let Ok(pid) = pid.trim().parse::<i32>() else {
            return;
        };
        // SAFETY: this PID is written by the scoped fake runtime launched for
        // this test; the guard exists only inside the Unix PTY test process.
        let _ = unsafe { libc::kill(pid, libc::SIGKILL) };
    }
}

impl Drop for FixtureChildGuard {
    fn drop(&mut self) {
        self.terminate();
    }
}

impl Session {
    fn start(binary: &str, root: &std::path::Path, cols: u16, rows: u16) -> Self {
        Self::start_with_options(binary, root, cols, rows, None)
    }

    fn start_with_core_binary(
        binary: &str,
        root: &std::path::Path,
        cols: u16,
        rows: u16,
        core_binary: Option<&std::path::Path>,
    ) -> Self {
        Self::start_with_options(binary, root, cols, rows, core_binary)
    }

    fn start_with_options(
        binary: &str,
        root: &std::path::Path,
        cols: u16,
        rows: u16,
        core_binary: Option<&std::path::Path>,
    ) -> Self {
        Self::start_with_data_home_options(binary, root, cols, rows, core_binary, None)
    }

    fn start_with_data_home_options(
        binary: &str,
        root: &std::path::Path,
        cols: u16,
        rows: u16,
        core_binary: Option<&std::path::Path>,
        data_home: Option<&std::path::Path>,
    ) -> Self {
        let mut master_fd: libc::c_int = 0;
        let mut slave_fd: libc::c_int = 0;
        let window = libc::winsize {
            ws_row: rows,
            ws_col: cols,
            ws_xpixel: 0,
            ws_ypixel: 0,
        };

        #[cfg(target_os = "macos")]
        let window_ptr: *mut libc::winsize = std::ptr::addr_of!(window).cast_mut();
        #[cfg(not(target_os = "macos"))]
        let window_ptr: *const libc::winsize = std::ptr::addr_of!(window);

        let result = unsafe {
            libc::openpty(
                &mut master_fd,
                &mut slave_fd,
                std::ptr::null_mut(),
                std::ptr::null_mut(),
                window_ptr,
            )
        };
        assert_eq!(result, 0, "openpty failed");
        let mut command = Command::new(binary);
        command.current_dir(root);
        if let Some(data_home) = data_home {
            let runtime_dir = data_home.join("runtime");
            std::fs::create_dir_all(&runtime_dir).expect("create isolated XDG runtime directory");
            let mut runtime_permissions = std::fs::metadata(&runtime_dir)
                .expect("inspect isolated XDG runtime directory")
                .permissions();
            runtime_permissions.set_mode(0o700);
            std::fs::set_permissions(&runtime_dir, runtime_permissions)
                .expect("restrict isolated XDG runtime directory");
            command.env("XDG_DATA_HOME", data_home);
            command.env("XDG_CONFIG_HOME", data_home.join("config"));
            command.env("XDG_CACHE_HOME", data_home.join("cache"));
            command.env("XDG_STATE_HOME", data_home.join("state"));
            command.env("XDG_RUNTIME_DIR", runtime_dir);
            command.env("HOME", data_home);
        }
        if let Some(core_binary) = core_binary {
            command.env("GLASS_CORE_BINARY", core_binary);
        }
        // Give the app this PTY as its controlling terminal. Otherwise
        // /dev/tty can refer to the runner's terminal, with different input
        // and dimensions from the slave wired to the child's stdio.
        unsafe {
            command.pre_exec(|| {
                if libc::setsid() == -1
                    || libc::ioctl(libc::STDIN_FILENO, libc::TIOCSCTTY as libc::c_ulong, 0) == -1
                {
                    return Err(std::io::Error::last_os_error());
                }
                Ok(())
            });
        }
        let child = command
            .stdin(unsafe { Stdio::from(std::fs::File::from_raw_fd(slave_fd)) })
            .stdout(unsafe { Stdio::from(std::fs::File::from_raw_fd(libc::dup(slave_fd))) })
            .stderr(unsafe { Stdio::from(std::fs::File::from_raw_fd(libc::dup(slave_fd))) })
            .spawn()
            .expect("spawn glass");
        let master = unsafe { std::fs::File::from_raw_fd(master_fd) };
        let mut session = Self {
            child,
            master,
            buffer: Vec::new(),
            terminal: vt100::Parser::new(rows, cols, 0),
            terminated: false,
        };
        // CI and cold release binaries can spend a few seconds discovering
        // the workspace before the first frame; do not send Ctrl+C into a
        // process that has not entered its event loop yet.
        session.settle(Duration::from_millis(4000));
        session
    }

    /// Poll output until `probe` appears or the deadline passes.
    fn wait_for(&mut self, probe: &str, timeout: Duration) -> bool {
        let deadline = Instant::now() + timeout;
        while Instant::now() < deadline {
            self.settle(Duration::from_millis(200));
            if self.visible_output().contains(probe)
                || self.terminal.screen().contents().contains(probe)
            {
                return true;
            }
        }
        false
    }

    fn wait_for_composer_text(&mut self, probe: &str, timeout: Duration) -> bool {
        let compact_probe = probe
            .chars()
            .filter(|character| !character.is_whitespace())
            .collect::<String>();
        let deadline = Instant::now() + timeout;
        while Instant::now() < deadline {
            self.settle(Duration::from_millis(200));
            // The TUI redraws the cursor after each typed cell. Removing that
            // marker from the captured stream reconstructs the visible line
            // without requiring the test to mistake the cursor for user text.
            let screen = self.terminal.screen().contents();
            if [self.visible_output(), screen.clone()]
                .iter()
                .any(|output| {
                    output
                        .replace('▌', "")
                        .lines()
                        .any(|line| line.contains(probe))
                })
            {
                return true;
            }
            // Ratatui lays out wrapped input as separate terminal rows,
            // including wraps inside long paths and URLs. These row breaks
            // are not characters in the user's draft; persistence assertions
            // below still verify its exact bytes and cursor separately.
            if screen
                .chars()
                .filter(|character| !character.is_whitespace() && *character != '▌')
                .collect::<String>()
                .contains(&compact_probe)
            {
                return true;
            }
        }
        false
    }

    fn wait_for_visible(&mut self, probe: &str, timeout: Duration) -> bool {
        let deadline = Instant::now() + timeout;
        while Instant::now() < deadline {
            self.settle(Duration::from_millis(200));
            if self.visible_output().contains(probe)
                || self.terminal.screen().contents().contains(probe)
            {
                return true;
            }
        }
        false
    }

    fn wait_for_screen(&mut self, probe: &str, timeout: Duration) -> bool {
        let deadline = Instant::now() + timeout;
        while Instant::now() < deadline {
            self.settle(Duration::from_millis(200));
            if self.terminal.screen().contents().contains(probe) {
                return true;
            }
        }
        false
    }

    fn wait_for_screen_without(&mut self, probe: &str, timeout: Duration) -> bool {
        let deadline = Instant::now() + timeout;
        while Instant::now() < deadline {
            self.settle(Duration::from_millis(200));
            if !self.terminal.screen().contents().contains(probe) {
                return true;
            }
        }
        false
    }

    /// Poll only output emitted after `offset`; stale full-screen redraws from
    /// earlier commands must not satisfy a later interaction assertion.
    fn wait_for_output_after(&mut self, offset: usize, probe: &str, timeout: Duration) -> bool {
        // Ratatui can place spaces with cursor moves rather than writing them.
        // Check the reconstructed screen too, but only for text absent at the
        // checkpoint so a stale panel cannot satisfy a later command.
        let (rows, cols) = self.terminal.screen().size();
        let mut checkpoint = vt100::Parser::new(rows, cols, 0);
        checkpoint.process(&self.buffer[..offset.min(self.buffer.len())]);
        let was_visible = checkpoint.screen().contents().contains(probe);
        let deadline = Instant::now() + timeout;
        while Instant::now() < deadline {
            self.settle(Duration::from_millis(200));
            if self.visible_output_from(offset).contains(probe)
                || (!was_visible
                    && self.buffer.len() > offset
                    && self.terminal.screen().contents().contains(probe))
            {
                return true;
            }
        }
        false
    }

    fn wait_for_raw(&mut self, probe: &str, timeout: Duration) -> bool {
        let deadline = Instant::now() + timeout;
        while Instant::now() < deadline {
            self.settle(Duration::from_millis(200));
            if self.output().contains(probe) {
                return true;
            }
        }
        false
    }

    fn wait_for_raw_after(&mut self, offset: usize, probe: &str, timeout: Duration) -> bool {
        let deadline = Instant::now() + timeout;
        while Instant::now() < deadline {
            self.settle(Duration::from_millis(200));
            if self.buffer[offset.min(self.buffer.len())..]
                .windows(probe.len())
                .any(|window| window == probe.as_bytes())
            {
                return true;
            }
        }
        false
    }

    fn visible_output(&self) -> String {
        self.visible_output_from(0)
    }

    fn visible_output_from(&self, offset: usize) -> String {
        let raw = String::from_utf8_lossy(&self.buffer[offset.min(self.buffer.len())..]);
        let mut visible = String::with_capacity(raw.len());
        let mut characters = raw.chars();
        while let Some(character) = characters.next() {
            if character != '\x1b' {
                if character == '\r' {
                    visible.push('\n');
                } else if !character.is_control() {
                    visible.push(character);
                }
                continue;
            }
            let Some(next) = characters.next() else {
                break;
            };
            if next == '[' {
                for sequence_character in characters.by_ref() {
                    if ('@'..='~').contains(&sequence_character) {
                        break;
                    }
                }
            } else if next == ']' {
                for sequence_character in characters.by_ref() {
                    if sequence_character == '\x07' {
                        break;
                    }
                }
            }
        }
        visible
    }

    fn wait_for_exit(&mut self, timeout: Duration) -> bool {
        let deadline = Instant::now() + timeout;
        while Instant::now() < deadline {
            if self.child.try_wait().unwrap_or(None).is_some() {
                return true;
            }
            self.settle(Duration::from_millis(50));
            std::thread::sleep(Duration::from_millis(10));
        }
        self.child.try_wait().unwrap_or(None).is_some()
    }

    fn set_window(&mut self, cols: u16, rows: u16) {
        self.terminal.set_size(rows, cols);
        unsafe {
            libc::ioctl(
                self.master.as_raw_fd(),
                libc::TIOCSWINSZ,
                &libc::winsize {
                    ws_row: rows,
                    ws_col: cols,
                    ws_xpixel: 0,
                    ws_ypixel: 0,
                },
            );
        }
    }

    fn send(&mut self, keys: &[u8]) {
        self.master.write_all(keys).expect("write keys");
        self.master.flush().expect("flush");
        // Let crossterm finish an isolated Escape before the next test key.
        // Otherwise a fast Escape + printable byte can be parsed as one
        // sequence and exercise the wrong input mode.
        if keys.contains(&0x1b) {
            self.settle(Duration::from_millis(300));
        }
    }

    fn send_slowly(&mut self, keys: &[u8], interval: Duration) {
        for key in keys {
            self.send(std::slice::from_ref(key));
            // A real terminal consumes redraws while the user types. Drain
            // this PTY too, so a long command cannot fill its output buffer
            // and block the application's event loop before Enter arrives.
            self.settle(interval);
        }
    }

    fn settle(&mut self, wait: Duration) {
        let deadline = Instant::now() + wait;
        let mut chunk = [0u8; 8192];
        while Instant::now() < deadline {
            let timeout = libc::timeval {
                tv_sec: 0,
                tv_usec: 50_000,
            };
            let mut polls = [libc::pollfd {
                fd: self.master.as_raw_fd(),
                events: libc::POLLIN,
                revents: 0,
            }];
            let ready = unsafe { libc::poll(polls.as_mut_ptr(), 1, 50) };
            if ready > 0 {
                match self.master.read(&mut chunk) {
                    Ok(0) => break,
                    Ok(n) => {
                        self.terminal.process(&chunk[..n]);
                        self.buffer.extend_from_slice(&chunk[..n]);
                    }
                    Err(_) => break,
                }
            }
            let _ = timeout;
        }
    }

    fn output(&self) -> String {
        String::from_utf8_lossy(&self.buffer).into_owned()
    }

    fn clear_output(&mut self) {
        self.buffer.clear();
    }

    fn wait_for_agent_surface(&mut self) {
        assert!(
            self.wait_for("▌", Duration::from_secs(5)),
            "Agent surface did not open\n{}",
            self.output_tail()
        );
    }

    fn wait_for_agent_surface_with_probe(&mut self, _probe: &str) {
        self.wait_for_agent_surface();
    }

    fn output_tail(&self) -> String {
        self.terminal.screen().contents()
    }

    fn kill(&mut self) {
        if self.terminated {
            return;
        }
        self.terminated = true;
        // start_with_data_home_options gives each fixture its own session and
        // process group. Stop its runtime and helper children along with the
        // TUI so a failed assertion cannot leave them running on the host.
        // SAFETY: the group ID is the PID of the child session we created.
        unsafe {
            libc::killpg(self.child.id() as i32, libc::SIGTERM);
        }
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

fn fake_core_binary(_root: &std::path::Path) -> std::path::PathBuf {
    fake_core_binary_with_mode("mixed")
}

fn fake_core_binary_with_mode(mode: &str) -> std::path::PathBuf {
    let sequence = NEXT_ROOT.fetch_add(1, Ordering::Relaxed);
    let path = std::env::temp_dir().join(format!(
        "glass-e2e-fake-core-{}-{sequence}",
        std::process::id()
    ));
    std::fs::create_dir_all(path.parent().expect("fake binary parent")).unwrap();
    let fixture = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures/fake_glass_core_runtime.py");
    std::fs::write(
        &path,
        format!(
            "#!/bin/sh\nif [ \"$1\" = \"--version\" ]; then printf 'glass-core {}\\n'; exit 0; fi\nif [ $# -eq 0 ]; then printf 'FAKE GLASS CORE NATIVE UI\\n'; exit 0; fi\nexec python3 '{}' '{}' \"$@\"\n",
            env!("CARGO_PKG_VERSION"),
            fixture.display(),
            mode
        ),
    )
    .unwrap();
    let mut permissions = std::fs::metadata(&path).unwrap().permissions();
    permissions.set_mode(0o755);
    std::fs::set_permissions(&path, permissions).unwrap();
    path
}

impl Drop for Session {
    fn drop(&mut self) {
        if std::thread::panicking() {
            eprintln!("Final terminal frame:\n{}", self.output_tail());
            if let Some(directory) = std::env::var_os("GLASS_PTY_CAPTURE_DIR") {
                let (rows, cols) = self.terminal.screen().size();
                let name = std::thread::current()
                    .name()
                    .unwrap_or("unnamed")
                    .replace(['/', ':'], "_");
                let path = std::path::PathBuf::from(directory)
                    .join(format!("failure-{name}-{cols}x{rows}.ansi"));
                let _ = std::fs::write(path, &self.buffer);
            }
        }
        self.kill();
    }
}

fn workspace_root() -> std::path::PathBuf {
    let sequence = NEXT_ROOT.fetch_add(1, Ordering::Relaxed);
    let root =
        std::env::temp_dir().join(format!("glass-e2e-pty-{}-{sequence}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    std::fs::create_dir_all(&root).unwrap();
    std::fs::write(
        root.join("Cargo.toml"),
        "[package]\nname='e2e'\nversion='0.1.0'\n",
    )
    .unwrap();
    root
}

fn git_workspace_root() -> std::path::PathBuf {
    let root = workspace_root();
    for (args, message) in [
        (vec!["init", "-q"], "git init"),
        (
            vec!["config", "user.email", "glass@example.test"],
            "git email",
        ),
        (vec!["config", "user.name", "Glass E2E"], "git name"),
    ] {
        let status = Command::new("git")
            .current_dir(&root)
            .args(args)
            .status()
            .unwrap_or_else(|error| panic!("{message} failed to start: {error}"));
        assert!(status.success(), "{message} failed with {status}");
    }
    std::fs::write(root.join("a-first.txt"), "before\n").unwrap();
    std::fs::write(root.join("b-second.txt"), "before\n").unwrap();
    let status = Command::new("git")
        .current_dir(&root)
        .args(["add", "."])
        .status()
        .expect("git add failed to start");
    assert!(status.success(), "git add failed with {status}");
    let status = Command::new("git")
        .current_dir(&root)
        .args(["commit", "-qm", "initial"])
        .status()
        .expect("git commit failed to start");
    assert!(status.success(), "git commit failed with {status}");
    std::fs::write(root.join("a-first.txt"), "before\na-first change\n").unwrap();
    std::fs::write(root.join("b-second.txt"), "before\nb-second change\n").unwrap();
    root
}

fn seed_attention_proposal(root: &std::path::Path, data_home: &std::path::Path) {
    use sha2::Digest;

    let root = std::fs::canonicalize(root).expect("canonicalize attention workspace");
    let digest = sha2::Sha256::digest(root.to_string_lossy().as_bytes());
    let project_id = digest
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect::<String>();
    let timeline_path = data_home
        .join("glass/development")
        .join(project_id)
        .join("timeline.jsonl");
    let mut timeline = glass_dev::development::Timeline::open(timeline_path)
        .expect("open isolated attention timeline");
    let actor = glass_dev::development::Actor::external("pty-fixture");
    timeline
        .record(
            actor.clone(),
            glass_dev::development::DevelopmentEventKind::EditorProposalCreated,
            root.to_string_lossy(),
            serde_json::json!({
                "id": "proposal-pty-inbox",
                "path": "a-first.txt",
                "summary": "inbox-review",
                "actor": actor,
                "baseHash": "fixture-base",
                "baseRevision": 1,
                "original": "before\na-first change\n",
                "proposed": "before\nproposal change\n",
                "state": "pending",
                "createdRevision": 1,
                "updatedRevision": 1
            }),
        )
        .expect("seed attention proposal event");
}

fn binary() -> String {
    std::env::var("GLASS_E2E_BINARY").unwrap_or_else(|_| env!("CARGO_BIN_EXE_glass").to_string())
}

fn send_ctrl_shift_a(session: &mut Session) {
    // CSI-u reports the physical A key together with Ctrl+Shift. A plain
    // Ctrl+A byte loses Shift and cannot exercise this shortcut.
    session.send(b"\x1b[65;6u");
}

fn send_ctrl_shift_t(session: &mut Session) {
    // CSI-u preserves the physical T key with Ctrl+Shift modifiers.
    session.send(b"\x1b[84;6u");
}

fn send_ctrl_c(session: &mut Session) {
    // A raw ETX byte raises SIGINT on many PTY configurations before crossterm
    // can see a key event. CSI-u preserves the intended Ctrl+C key event.
    session.send(b"\x1b[99;5u");
}

fn send_alt_digit(session: &mut Session, digit: u8) {
    assert!((b'1'..=b'5').contains(&digit));
    session.send(format!("\x1b[{};3u", digit).as_bytes());
}

fn start_core_conversation(session: &mut Session, role: &str, task: &str) {
    session.send(b"/");
    session.send(b"glass agent spawn");
    assert!(
        session.wait_for("Start Core conversation", Duration::from_secs(5)),
        "Core conversation action did not appear after filtering\n{}",
        session.output_tail()
    );
    session.send(b"\t");
    let completed = "/glass agent spawn ROLE TASK";
    assert!(
        session.wait_for(completed, Duration::from_secs(5)),
        "slash completion did not provide the Core conversation arguments\n{}",
        session.output_tail()
    );
    session.send(&[0x7f; 9]);
    session.send_slowly(
        format!("{role} {task}").as_bytes(),
        Duration::from_millis(20),
    );
    let offset = session.buffer.len();
    session.send(b"\r");
    retry_spawn_after_busy(session, role, task, offset);
}

fn retry_spawn_after_busy(session: &mut Session, role: &str, task: &str, mut offset: usize) {
    for _ in 0..3 {
        if session.wait_for_output_after(offset, "Spawned agent-", Duration::from_secs(2)) {
            return;
        }
        let screen = session.terminal.screen().contents();
        if !screen.contains("development conflict: workspace busy") {
            return;
        }
        // Retry only the explicit lock failure. Callers still verify the
        // expected agent IDs and persisted rows, including duplicate counts.
        session.send(b"\x0b");
        offset = session.buffer.len();
        session.send_slowly(
            format!("agent spawn {role} {task}\r").as_bytes(),
            Duration::from_millis(20),
        );
    }
}

fn start_core_conversation_in_current_palette(session: &mut Session, role: &str, task: &str) {
    session.clear_output();
    session.send(b"/");
    session.send(b"glass agent spawn");
    assert!(
        session.wait_for("Start Core conversation", Duration::from_secs(5)),
        "Core conversation action did not appear after filtering\n{}",
        session.output_tail()
    );
    session.send(b"\t");
    let completed = "/glass agent spawn ROLE TASK";
    assert!(
        session.wait_for(completed, Duration::from_secs(5)),
        "slash completion did not provide the Core conversation arguments\n{}",
        session.output_tail()
    );
    session.send(&[0x7f; 9]);
    session.send_slowly(
        format!("{role} {task}").as_bytes(),
        Duration::from_millis(20),
    );
    session.send(b"\r");
}

fn complete_glass_action(
    session: &mut Session,
    query: &str,
    label: &str,
    completion: &str,
    args: &str,
) {
    session.send(b"/");
    session.send(query.as_bytes());
    assert!(
        session.wait_for_screen(label, Duration::from_secs(5)),
        "Glass action {label:?} was not discoverable for query {query:?}\n{}",
        session.output_tail()
    );
    session.send(b"\t");
    let expected = format!("/glass {completion}");
    assert!(
        session.wait_for_screen(&expected, Duration::from_secs(5)),
        "Glass action completion did not produce {expected:?}\n{}",
        session.output_tail()
    );
    let placeholder = completion
        .split_whitespace()
        .skip(2)
        .collect::<Vec<_>>()
        .join(" ");
    session.send(&vec![0x7f; placeholder.len()]);
    session.send_slowly(args.as_bytes(), Duration::from_millis(20));
    session.send(b"\r");
}

fn select_project_thread(session: &mut Session, current: usize, target: usize) {
    send_ctrl_shift_t(session);
    assert!(session.wait_for_visible("PROJECT THREADS", Duration::from_secs(5)));
    if target < current {
        session.send(&b"\x1b[A".repeat(current - target));
    } else {
        session.send(&b"\x1b[B".repeat(target - current));
    }
    session.send(b"\r");
    assert!(session.wait_for_screen("CORE  ", Duration::from_secs(5)));
}

fn open_send_retry_review(session: &mut Session, title: &str) {
    for _ in 0..3 {
        session.send(b"\x1b[27u\x0b");
        session.send_slowly(b"agent retry\r", Duration::from_millis(20));
        if session.wait_for_screen(title, Duration::from_secs(3)) {
            return;
        }
        assert!(
            session
                .terminal
                .screen()
                .contents()
                .contains("Could not verify"),
            "retry did not open its review or report transient contention\n{}",
            session.output_tail()
        );
        session.settle(Duration::from_secs(1));
    }
    panic!("retry review did not open\n{}", session.output_tail());
}

fn wait_for_saved_thread_draft(
    session: &mut Session,
    registry_path: &std::path::Path,
    role: &str,
    text: &str,
    cursor: usize,
) -> serde_json::Value {
    let deadline = Instant::now() + Duration::from_secs(8);
    loop {
        let registry: serde_json::Value =
            serde_json::from_slice(&std::fs::read(registry_path).unwrap()).unwrap();
        let saved = registry["threads"]
            .as_array()
            .and_then(|threads| threads.iter().find(|thread| thread["role"] == role))
            .is_some_and(|thread| {
                thread["composerDraft"]["text"] == text
                    && thread["composerDraft"]["cursor"] == cursor
            });
        if saved {
            return registry;
        }
        assert!(
            Instant::now() < deadline,
            "{role} draft/cursor was not persisted: {registry}"
        );
        session.settle(Duration::from_millis(100));
    }
}

fn wait_for_saved_thread_draft_id(
    session: &mut Session,
    registry_path: &std::path::Path,
    thread_id: &str,
    text: &str,
    cursor: usize,
) -> serde_json::Value {
    let deadline = Instant::now() + Duration::from_secs(8);
    loop {
        let registry: serde_json::Value =
            serde_json::from_slice(&std::fs::read(registry_path).unwrap()).unwrap();
        let saved = registry["threads"].as_array().is_some_and(|threads| {
            threads.iter().any(|thread| {
                thread["threadId"] == thread_id
                    && thread["composerDraft"]["text"] == text
                    && thread["composerDraft"]["cursor"] == cursor
            })
        });
        if saved {
            return registry;
        }
        assert!(
            Instant::now() < deadline,
            "thread {thread_id} draft/cursor was not persisted: {registry}"
        );
        session.settle(Duration::from_millis(100));
    }
}

fn verify_selected_thread_draft_cursor(
    session: &mut Session,
    registry_path: &std::path::Path,
    role: &str,
    text: &str,
    cursor: usize,
) {
    let mut inserted = text.to_owned();
    inserted.insert(cursor, 'X');
    session.send(b"X");
    wait_for_saved_thread_draft(session, registry_path, role, &inserted, cursor + 1);
    session.send(b"\x7f");
    wait_for_saved_thread_draft(session, registry_path, role, text, cursor);
}

fn seed_project_threads(root: &std::path::Path) {
    use std::os::unix::fs::MetadataExt;

    let canonical_root = std::fs::canonicalize(root).unwrap();
    let metadata = std::fs::metadata(&canonical_root).unwrap();
    let threads = ["First thread", "Second thread", "Third thread"]
        .into_iter()
        .enumerate()
        .map(|(index, title)| {
            serde_json::json!({
                "threadId": format!("thread-{:032x}", index + 1),
                "title": title,
                "role": title,
                "createdAtMs": 1,
                "runs": [{
                    "runId": format!("run-{:032x}", index + 1),
                    "engine": "glass-core",
                    "coreSessionId": null,
                    "classification": "completed"
                }],
                "sendAttempts": [],
                "composerDraft": null,
                "followUpQueue": null
            })
        })
        .collect::<Vec<_>>();
    let registry = serde_json::json!({
        "version": 1,
        "projectIdentity": {
            "canonicalRoot": canonical_root,
            "device": metadata.dev(),
            "inode": metadata.ino()
        },
        "threads": threads
    });
    let directory = root.join(".glass/threads");
    std::fs::create_dir_all(&directory).unwrap();
    std::fs::write(
        directory.join("registry.json"),
        serde_json::to_vec_pretty(&registry).unwrap(),
    )
    .unwrap();
}

fn seed_uncertain_send_attempt(root: &std::path::Path, text: &str) {
    use std::os::unix::fs::MetadataExt;

    let canonical_root = std::fs::canonicalize(root).unwrap();
    let metadata = std::fs::metadata(&canonical_root).unwrap();
    let directory = root.join(".glass/threads");
    std::fs::create_dir_all(&directory).unwrap();
    let registry = serde_json::json!({
        "version": 1,
        "projectIdentity": {
            "canonicalRoot": canonical_root,
            "device": metadata.dev(),
            "inode": metadata.ino()
        },
        "threads": [{
            "threadId": "thread-00000000000000000000000000000001",
            "title": "Uncertain delivery",
            "role": "assistant",
            "createdAtMs": 1,
            "runs": [{
                "runId": "run-00000000000000000000000000000001",
                "engine": "glass-core",
                "coreSessionId": "fixture-session",
                "classification": "working"
            }],
            "sendAttempts": [{
                "attemptId": "attempt-00000000000000000000000000000001",
                "clientMessageId": "client-e2e-uncertain",
                "targetRunId": "run-00000000000000000000000000000001",
                "mode": "prompt",
                "text": text,
                "status": "working",
                "engineRequestId": "fixture-request-1",
                "createdAtMs": 2
            }],
            "composerDraft": null,
            "followUpQueue": null
        }]
    });
    std::fs::write(
        directory.join("registry.json"),
        serde_json::to_vec_pretty(&registry).unwrap(),
    )
    .unwrap();
}

fn seed_failed_send_attempt(root: &std::path::Path, text: &str) {
    seed_uncertain_send_attempt(root, text);
    let path = root.join(".glass/threads/registry.json");
    let mut registry: serde_json::Value =
        serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
    registry["threads"][0]["title"] = serde_json::json!("Failed Core turn");
    registry["threads"][0]["runs"][0]["classification"] = serde_json::json!("idle");
    registry["threads"][0]["sendAttempts"][0]["status"] = serde_json::json!("failed");
    std::fs::write(path, serde_json::to_vec_pretty(&registry).unwrap()).unwrap();
}

#[test]
fn ctrl_c_requires_confirmation_from_every_input_mode() {
    if std::env::var("GLASS_E2E").ok().as_deref() != Some("1") {
        return;
    }
    let root = workspace_root();
    let bin = binary();

    // Plain navigation mode.
    let mut session = Session::start(&bin, &root, 100, 28);
    assert!(
        session.wait_for("GLASS", Duration::from_secs(8)),
        "navigation frame never rendered"
    );
    send_ctrl_c(&mut session);
    assert!(
        session.wait_for("QUIT?", Duration::from_secs(5)),
        "Ctrl+C must open quit confirmation from navigation mode"
    );
    assert!(
        !session.wait_for_exit(Duration::from_millis(300)),
        "Ctrl+C must not exit before confirmation"
    );
    session.clear_output();
    session.send(b"\x1b");
    session.send(b"y");
    assert!(
        !session.wait_for_exit(Duration::from_millis(300)),
        "Escape must dismiss quit confirmation before a later key is processed\n{}",
        session.output_tail()
    );
    session.clear_output();
    send_ctrl_c(&mut session);
    session.send(b"y");
    assert!(
        session.wait_for_exit(Duration::from_secs(5)),
        "confirmed quit must exit navigation mode; output bytes={}",
        session.buffer.len()
    );
    session.kill();

    // Composer mode: Ctrl+C must ask before quitting, not insert a literal 'c'.
    let fake_core = fake_core_binary(&root);
    let mut session = Session::start_with_core_binary(&bin, &root, 100, 28, Some(&fake_core));
    assert!(
        session.wait_for("GLASS", Duration::from_secs(8)),
        "composer navigation frame never rendered"
    );
    session.wait_for_agent_surface();
    send_ctrl_c(&mut session);
    assert!(
        session.wait_for("QUIT?", Duration::from_secs(5)),
        "Ctrl+C must open quit confirmation from composer mode\n{}",
        session.output_tail()
    );
    assert!(
        !session.wait_for_exit(Duration::from_millis(300)),
        "Ctrl+C must not exit composer mode before confirmation"
    );
    session.send(b"y");
    assert!(
        session.wait_for_exit(Duration::from_secs(5)),
        "confirmed quit must exit composer mode; output bytes={}",
        session.buffer.len()
    );
    session.kill();
    let _ = std::fs::remove_file(fake_core);
}

#[test]
fn action_menu_opens_and_renders_entries() {
    if std::env::var("GLASS_E2E").ok().as_deref() != Some("1") {
        return;
    }
    let root = workspace_root();
    let mut session = Session::start(&binary(), &root, 118, 32);
    assert!(
        session.wait_for("GLASS", Duration::from_secs(8)),
        "first frame never rendered"
    );
    send_alt_digit(&mut session, b'4');
    assert!(
        session.wait_for("TERMINAL", Duration::from_secs(5)),
        "terminal surface never rendered"
    );
    session.send(b"a");
    assert!(
        session.wait_for("Start detected suite", Duration::from_secs(5)),
        "action menu entries missing"
    );
    session.send(b"\x1b");
    session.settle(Duration::from_millis(300));
    session.kill();
}

#[test]
fn app_target_picker_failure_keeps_tui_recoverable() {
    if std::env::var("GLASS_E2E").ok().as_deref() != Some("1") {
        return;
    }
    let root = workspace_root();
    let mut session = Session::start(&binary(), &root, 118, 32);
    assert!(
        session.wait_for("GLASS", Duration::from_secs(8)),
        "first frame never rendered"
    );
    session.wait_for_agent_surface();
    send_alt_digit(&mut session, b'3');
    assert!(
        session.wait_for_screen("No page open", Duration::from_secs(5)),
        "App surface never rendered"
    );
    session.send(b"T");
    assert!(
        session.wait_for("browser is not connected", Duration::from_secs(8)),
        "target picker failure did not report the disconnected browser\n{}",
        session.output_tail()
    );
    session.clear_output();
    send_alt_digit(&mut session, b'1');
    session.send(b"after-picker-failure");
    assert!(
        session.wait_for_composer_text("after-picker-failure", Duration::from_secs(5)),
        "target picker failure left the TUI unusable\n{}",
        session.output_tail()
    );
    session.kill();
}

#[test]
fn agent_composer_is_ready_and_first_typing_is_literal_with_offline_core_fixture() {
    if std::env::var("GLASS_E2E").ok().as_deref() != Some("1") {
        return;
    }
    let root = workspace_root();
    let fake_core = fake_core_binary(&root);
    let mut session = Session::start_with_core_binary(&binary(), &root, 118, 32, Some(&fake_core));
    assert!(
        session.wait_for("GLASS", Duration::from_secs(8)),
        "first frame never rendered"
    );
    session.wait_for_agent_surface();

    session.send(b"c-first-draft");
    assert!(
        session.wait_for_composer_text("c-first-draft", Duration::from_secs(5)),
        "first typing on Agent must enter the always-ready composer\n{}",
        session.output_tail()
    );
    session.send(b"\x15");
    assert!(session.wait_for("▌", Duration::from_secs(3)));
    session.kill();
    let _ = std::fs::remove_file(fake_core);
}

#[test]
fn workspace_navigation_keeps_agent_focus_and_opens_gc_slash_commands() {
    if std::env::var("GLASS_E2E").ok().as_deref() != Some("1") {
        return;
    }
    let root = workspace_root();
    std::fs::create_dir_all(root.join(".github/workflows")).unwrap();
    std::fs::write(
        root.join(".github/workflows/ci.yml"),
        "name: harmless navigation fixture\n",
    )
    .unwrap();
    for (path, contents) in [
        ("a-preview.txt", "ALPHA_PREVIEW_1\n"),
        ("b-preview.txt", "BETA_PREVIEW_2\n"),
        ("c-preview.txt", "GAMMA_PREVIEW_3\n"),
    ] {
        std::fs::write(root.join(path), contents).unwrap();
    }
    let data_home = root.join("data-home");
    let fake_core = fake_core_binary(&root);
    let mut session = Session::start_with_data_home_options(
        &binary(),
        &root,
        136,
        40,
        Some(&fake_core),
        Some(&data_home),
    );
    session.wait_for_agent_surface();

    // `/` is the first action at launch: GC's catalogue must be discoverable
    // without switching surfaces, opening a colon palette, or sending a turn.
    session.send(b"/");
    assert!(
        session.wait_for("/status", Duration::from_secs(8)),
        "fresh-launch slash menu did not discover Core commands\n{}",
        session.output_tail()
    );
    assert!(
        session.wait_for("/model", Duration::from_secs(2)),
        "Core catalogue omitted its interactive model command\n{}",
        session.output_tail()
    );
    session.send(b"status\r");
    assert!(
        session.wait_for("fixture-session", Duration::from_secs(8)),
        "runtime-safe /status did not reach GC\n{}",
        session.output_tail()
    );
    session.send(b"\x1b");
    session.clear_output();
    session.send(b"/");
    assert!(session.wait_for("/model", Duration::from_secs(5)));
    session.send(b"model");
    session.send(b"\r");
    assert!(
        session.wait_for("claude-opus-4", Duration::from_secs(20)),
        "/model should open its in-Glass provider model picker\n{}",
        session.output_tail()
    );
    assert!(
        !session
            .visible_output()
            .contains("FAKE GLASS CORE NATIVE UI"),
        "the command palette must stay inside Glass"
    );
    session.send(b"\x1b");
    session.send(b"\x1b");

    // Code navigation must update the focused preview as the selection moves.
    // Returning to Agent must not expose the old buffer as composer context.
    session.send(b"\x1b[50;3u"); // Alt-2: Code without stealing composer focus.
    assert!(
        session.wait_for("FILES", Duration::from_secs(5)),
        "Code surface did not open\n{}",
        session.output_tail()
    );
    session.send(b"\x10");
    assert!(
        session.wait_for("OPEN FILE", Duration::from_secs(5)),
        "file picker did not open from Code\n{}",
        session.output_tail()
    );
    session.send(b"a-preview.txt\r");
    assert!(
        session.wait_for("ALPHA_PREVIEW_1", Duration::from_secs(5)),
        "first preview fixture was not opened from Code\n{}",
        session.output_tail()
    );
    session.send(b"\x1b");
    session.clear_output();
    session.send(b"\x1b[B");
    assert!(
        session.wait_for("BETA_PREVIEW_2", Duration::from_secs(5)),
        "Down did not refresh the selected source preview\n{}",
        session.visible_output()
    );
    assert!(
        !session
            .terminal
            .screen()
            .contents()
            .contains("ALPHA_PREVIEW_1"),
        "preview stayed stuck on the first file after selection moved\n{}",
        session.output_tail()
    );
    session.send(b"\x10");
    assert!(session.wait_for("OPEN FILE", Duration::from_secs(5)));
    session.send(b".github/workflows/ci.yml\r");
    assert!(session.wait_for("ci.yml", Duration::from_secs(5)));
    session.send(b"\x1b");
    session.clear_output();
    session.send(b"\x1b[49;3u"); // Alt-1: return to Agent.
    assert!(
        session.wait_for_screen("CORE  ", Duration::from_secs(5)),
        "Agent composer was not immediately available\n{}",
        session.output_tail()
    );
    session.clear_output();
    session.send(b"x");
    assert!(
        session.wait_for_composer_text("x", Duration::from_secs(3)),
        "first printable key after returning to Agent did not enter its ready composer"
    );
    assert!(
        !session.terminal.screen().contents().contains("ci.yml"),
        "stale Code buffer leaked into the Agent composer\n{}",
        session.output_tail()
    );
    session.send(b"\x15");

    // Resize to a compact terminal without changing the selected surface or
    // focus, then visit App and return through Esc without revealing Code.
    session.set_window(80, 24);
    session.settle(Duration::from_millis(500));
    assert!(
        !session.visible_output().contains("ci.yml"),
        "terminal resize revealed the old source pane\n{}",
        session.output_tail()
    );
    session.send(b"\x1b[51;3u"); // Alt-3: App while the Agent composer is open.
    assert!(
        session.wait_for_screen("No page open", Duration::from_secs(5)),
        "App surface was not reachable after closing the composer\n{}",
        session.output_tail()
    );
    session.clear_output();
    session.send(b"\x1b[49;3u");
    session.wait_for_agent_surface();
    session.clear_output();
    session.send(b"1");
    assert!(
        session.wait_for_composer_text("1", Duration::from_secs(5)),
        "typing `1` on Agent changed surfaces instead of entering the composer\n{}",
        session.output_tail()
    );
    session.send(b"\x15"); // Ctrl-U clears the harmless draft fixture.
    assert!(session.wait_for("▌", Duration::from_secs(5)));
    assert!(
        !session.visible_output().contains("ci.yml"),
        "source buffer appeared after returning to Agent from App\n{}",
        session.output_tail()
    );
    session.kill();
    let _ = std::fs::remove_file(fake_core);
}

#[test]
fn tasks_palette_route_and_slash_refresh_use_selected_core_session() {
    if std::env::var("GLASS_E2E").ok().as_deref() != Some("1") {
        return;
    }
    let root = workspace_root();
    let fixture_state = root.join(".glass");
    std::fs::create_dir_all(&fixture_state).unwrap();
    std::fs::write(fixture_state.join("e2e-core-request-log"), "enabled").unwrap();
    let fake_core = fake_core_binary(&root);
    let mut session = Session::start_with_core_binary(&binary(), &root, 100, 30, Some(&fake_core));
    assert!(session.wait_for("GLASS", Duration::from_secs(8)));

    let turn_offset = session.buffer.len();
    session.send_slowly(b"task graph route fixture", Duration::from_millis(10));
    session.send(b"\r");
    let requests_path = fixture_state.join("e2e-core-requests.jsonl");
    let deadline = Instant::now() + Duration::from_secs(8);
    let mut saw_session_name = false;
    while Instant::now() < deadline {
        session.settle(Duration::from_millis(100));
        if std::fs::read_to_string(&requests_path)
            .unwrap_or_default()
            .contains("session/name")
        {
            saw_session_name = true;
            break;
        }
    }
    assert!(
        saw_session_name,
        "Core conversation was not created\n{}",
        session.output_tail()
    );
    assert!(
        session.wait_for_output_after(
            turn_offset,
            "handled task graph route fixture",
            Duration::from_secs(10)
        ),
        "Initial Core turn did not complete\n{}",
        session.output_tail()
    );

    // Ctrl-K must open the Glass action palette while the always-ready
    // composer owns focus. Typing the matching action label and pressing
    // Enter must select the action, not send that text as a Core prompt.
    let palette_offset = session.buffer.len();
    session.send(b"\x0b");
    session.send_slowly(b"open task tracking", Duration::from_millis(10));
    assert!(
        session.wait_for_output_after(palette_offset, "Open task tracking", Duration::from_secs(5)),
        "Tasks action did not appear for its exact label\n{}",
        session.output_tail()
    );
    let tasks_offset = session.buffer.len();
    session.send(b"\r");
    assert!(
        session.wait_for_output_after(tasks_offset, "TASKS", Duration::from_secs(5)),
        "Enter did not activate the selected Tasks route\n{}",
        session.output_tail()
    );
    assert!(
        !session.visible_output().contains("YOU  open task tracking"),
        "palette action text was incorrectly sent as a user prompt\n{}",
        session.output_tail()
    );

    // `/` opens the same owner-labeled palette on Tasks as on Agent. Refresh
    // the durable Core graph by selecting its explicit Glass host action.
    let refresh_offset = session.buffer.len();
    session.send(b"/");
    session.send_slowly(b"Refresh GC durable task graph", Duration::from_millis(10));
    assert!(session.wait_for_output_after(
        refresh_offset,
        "Refresh GC durable task graph",
        Duration::from_secs(5)
    ));
    session.send(b"\r");
    let deadline = Instant::now() + Duration::from_secs(8);
    let mut saw_task_graph = false;
    while Instant::now() < deadline {
        session.settle(Duration::from_millis(100));
        let requests = std::fs::read_to_string(&requests_path).unwrap_or_default();
        if requests.contains("durable/taskGraph") {
            saw_task_graph = true;
            break;
        }
    }
    assert!(
        saw_task_graph,
        "Tasks `/` did not request the selected Core durable task graph\n{}",
        session.output_tail()
    );
    assert!(
        session.wait_for_output_after(
            refresh_offset,
            "generation-fixture-1",
            Duration::from_secs(5)
        ),
        "fresh Core task-graph result was not rendered in Tasks\n{}",
        session.output_tail()
    );
    let visible = session.visible_output();
    assert!(
        visible.contains("gc.generation") && visible.contains("running"),
        "Tasks did not render the Core task's kind and state\n{}",
        session.output_tail()
    );
    assert!(
        session.wait_for_output_after(
            refresh_offset,
            "CORE · GC TASKS · 1",
            Duration::from_secs(5)
        ),
        "Tasks did not show the complete one-task fixture\n{}",
        session.output_tail()
    );
    assert!(
        !session.visible_output().contains("CORE · GC TASKS · 1+"),
        "A complete task graph must not advertise another page\n{}",
        session.output_tail()
    );
    assert!(!visible.contains("fixture prompt must not appear in the TUI"));
    assert!(!visible.contains("fixture checkpoint"));

    session.kill();
    let _ = std::fs::remove_file(fake_core);
    let _ = std::fs::remove_dir_all(root);
}

#[test]
fn fresh_start_first_composer_send_works_without_implicit_file_context() {
    if std::env::var("GLASS_E2E").ok().as_deref() != Some("1") {
        return;
    }
    let root = workspace_root();
    let active_file = "active-context-fixture.txt";
    std::fs::write(
        root.join(active_file),
        "fixture content that must never be sent implicitly\n",
    )
    .expect("write harmless active-file fixture");
    let fixture_state = root.join(".glass");
    std::fs::create_dir_all(&fixture_state).unwrap();
    std::fs::write(fixture_state.join("e2e-core-request-log"), "enabled").unwrap();
    let fake_core = fake_core_binary(&root);
    let mut session = Session::start_with_core_binary(&binary(), &root, 100, 28, Some(&fake_core));

    assert!(session.wait_for("GLASS", Duration::from_secs(8)));
    // Make a project file the active editor buffer before the first message.
    // The filename and contents are deliberately harmless; this exercises the
    // implicit-context regression without touching host credential files.
    send_alt_digit(&mut session, b'2');
    assert!(
        session.wait_for("fixture.txt", Duration::from_secs(5)),
        "Code surface did not render\n{}",
        session.output_tail()
    );
    session.send(b":open active-context-fixture.txt\r");
    assert!(
        session.wait_for("fixture content", Duration::from_secs(5)),
        "fixture file did not become the active editor buffer\n{}",
        session.output_tail()
    );
    session.send(b"i");
    assert!(session.wait_for("INSERT", Duration::from_secs(3)));
    session.send(b"\x1b");
    session.settle(Duration::from_millis(150));
    session.send(b"\x1b");
    assert!(
        session.wait_for("fixture content", Duration::from_secs(5)),
        "editor did not return to Code navigation\n{}",
        session.output_tail()
    );

    session.clear_output();
    send_alt_digit(&mut session, b'1');
    assert!(
        session.wait_for_screen("CORE  Idle", Duration::from_secs(5)),
        "Agent surface did not render on return\n{}",
        session.output_tail()
    );
    assert!(
        session.wait_for("▌", Duration::from_secs(5)),
        "composer was not ready for the first fresh-workspace message\n{}",
        session.output_tail()
    );
    session.send_slowly(b"fresh startup first send", Duration::from_millis(35));
    session.send(b"\r");
    assert!(
        session.wait_for("handled fresh startup first send", Duration::from_secs(12)),
        "fresh first message did not settle through Core\n{}",
        session.output_tail()
    );

    let requests = std::fs::read_to_string(fixture_state.join("e2e-core-requests.jsonl"))
        .expect("fake Core request log is present");
    let prompt_request = requests
        .lines()
        .filter_map(|line| serde_json::from_str::<serde_json::Value>(line).ok())
        .find(|request| request["method"] == "turn/prompt")
        .expect("fake Core received the first turn/prompt");
    let params = &prompt_request["params"];
    assert_eq!(params["text"], "fresh startup first send");
    assert!(
        params.get("context").is_none(),
        "ordinary first messages must not receive implicit active-file/project context: {params}"
    );
    let serialized_request = serde_json::to_string(params).unwrap();
    assert!(!serialized_request.contains(active_file));
    assert!(!serialized_request.contains("fixture content that must never be sent implicitly"));

    session.kill();
    let _ = std::fs::remove_file(fake_core);
    let _ = std::fs::remove_dir_all(root);
}

#[test]
fn code_composer_sends_only_explicit_multifile_context() {
    if std::env::var("GLASS_E2E").ok().as_deref() != Some("1") {
        return;
    }
    let root = workspace_root();
    let _root_guard = TemporaryProjectGuard(root.clone());
    std::fs::write(root.join("context-api.rs"), "pub fn api_marker() {}\n")
        .expect("write first context fixture");
    std::fs::write(root.join("context-model.rs"), "pub struct ModelMarker;\n")
        .expect("write second context fixture");
    let fixture_state = root.join(".glass");
    std::fs::create_dir_all(&fixture_state).unwrap();
    std::fs::write(fixture_state.join("e2e-core-request-log"), "enabled").unwrap();
    let launcher_dir = root.join("launcher");
    std::fs::create_dir_all(&launcher_dir).unwrap();
    let launcher = launcher_dir.join("glass");
    std::fs::hard_link(std::path::Path::new(&binary()), &launcher)
        .expect("link the exact Glass binary into the fixture launcher directory");
    let fake_core = fake_core_binary(&root);
    let adjacent_core = launcher_dir.join("glass-core");
    std::fs::copy(&fake_core, &adjacent_core).expect("install fake Core beside Glass");
    let mut permissions = std::fs::metadata(&adjacent_core).unwrap().permissions();
    permissions.set_mode(0o755);
    std::fs::set_permissions(&adjacent_core, permissions).unwrap();
    let mut core_guard =
        FixtureChildGuard::new(root.join(".glass/agent-sessions/fixture-runtime-pid"));
    let mut session = Session::start(&launcher.display().to_string(), &root, 100, 28);
    session.wait_for_agent_surface();
    // The resident runtime is lazy. Opening the command catalogue performs a
    // harmless protocol request and proves this isolated launcher selected
    // the adjacent fake Core before any prompt can be sent.
    session.send(b"/");
    assert!(
        session.wait_for("/status", Duration::from_secs(8)),
        "Core command catalogue did not load before the prompt\n{}",
        session.output_tail()
    );
    session.send(b"status\r");
    assert!(
        session.wait_for("fixture-session", Duration::from_secs(8)),
        "safe Core status request did not complete before the prompt\n{}",
        session.output_tail()
    );
    assert!(
        root.join(".glass/agent-sessions/fixture-runtime-pid")
            .is_file(),
        "adjacent fake Core did not start; refusing to send the PTY prompt"
    );
    session.send(b"\x1b");

    send_alt_digit(&mut session, b'2');
    assert!(session.wait_for("FILES", Duration::from_secs(5)));
    session.send(b":open context-api.rs\r");
    assert!(session.wait_for("api_marker", Duration::from_secs(5)));
    send_ctrl_shift_a(&mut session);
    assert!(
        session.wait_for("Attached context-api.rs", Duration::from_secs(5)),
        "Ctrl-Shift-A did not attach the focused file\n{}",
        session.output_tail()
    );
    session.send(b"\x1b");

    session.send(b":open context-model.rs\r");
    assert!(session.wait_for("ModelMarker", Duration::from_secs(5)));
    send_ctrl_shift_a(&mut session);
    assert!(
        session.wait_for("Attached context-model.rs", Duration::from_secs(5)),
        "Ctrl-Shift-A did not attach the second file\n{}",
        session.output_tail()
    );
    session.send(b"\x0c"); // Ctrl-L asks with the attached Code context.
    assert!(session.wait_for("▌", Duration::from_secs(3)));
    session.send_slowly(b"explain the relationship", Duration::from_millis(20));
    session.send(b"\r");
    let requests_path = fixture_state.join("e2e-core-requests.jsonl");
    let deadline = Instant::now() + Duration::from_secs(12);
    let mut request_log = String::new();
    while Instant::now() < deadline {
        session.settle(Duration::from_millis(100));
        request_log = std::fs::read_to_string(&requests_path).unwrap_or_default();
        if request_log.contains("\"method\":\"turn/prompt\"") {
            break;
        }
    }
    assert!(
        request_log.contains("\"method\":\"turn/prompt\""),
        "Code composer did not send the prompt to the isolated Core fixture\n{}",
        session.output_tail()
    );

    let prompt = request_log
        .lines()
        .filter_map(|line| serde_json::from_str::<serde_json::Value>(line).ok())
        .find(|request| request["method"] == "turn/prompt")
        .expect("Core received the Code prompt");
    let code = &prompt["params"]["context"][0]["value"]["code"];
    assert_eq!(code["schemaVersion"], "glass.code-context.v1");
    let files = code["files"].as_array().expect("two-file context");
    assert_eq!(files.len(), 2);
    assert_eq!(files[0]["path"], "context-api.rs");
    assert_eq!(files[0]["content"], "pub fn api_marker() {}\n");
    assert_eq!(files[1]["path"], "context-model.rs");
    assert_eq!(files[1]["content"], "pub struct ModelMarker;\n");
    let serialized = serde_json::to_string(code).unwrap();
    assert!(!serialized.contains("README.md"));

    session.kill();
    core_guard.terminate();
    let _ = std::fs::remove_file(fake_core);
}

#[test]
fn agent_scrollback_navigates_transcript_in_compact_and_desktop_pty() {
    if std::env::var("GLASS_E2E").ok().as_deref() != Some("1") {
        return;
    }
    let fake_core = fake_core_binary_with_mode("mixed");
    for (cols, rows) in [(58, 24), (80, 24), (120, 36)] {
        let root = workspace_root();
        let fixture_state = root.join(".glass");
        std::fs::create_dir_all(&fixture_state).unwrap();
        std::fs::write(fixture_state.join("e2e-core-request-log"), "enabled").unwrap();
        let mut session =
            Session::start_with_core_binary(&binary(), &root, cols, rows, Some(&fake_core));
        session.wait_for_agent_surface();

        for index in 0..10 {
            let prompt = format!("scroll fixture {index}");
            session.send(prompt.as_bytes());
            session.send(b"\r");
            let response = format!("handled {prompt}");
            assert!(
                session.wait_for(&response, Duration::from_secs(8)),
                "fake Core response {index} did not settle at {cols}x{rows}\n{}",
                session.output_tail()
            );
        }

        assert!(
            session.wait_for_screen("scroll fixture 9", Duration::from_secs(5)),
            "latest conversation turn was not visible at {cols}x{rows}"
        );

        if let Some(capture_dir) = std::env::var_os("GLASS_PTY_CAPTURE_DIR") {
            let capture_dir = std::path::PathBuf::from(capture_dir);
            std::fs::create_dir_all(&capture_dir).unwrap();
            std::fs::write(
                capture_dir.join(format!("agent-transcript-{cols}x{rows}.ansi")),
                &session.buffer,
            )
            .expect("save synthetic conversation PTY evidence");
        }

        session.send(b"\x1b[5~"); // PageUp
        assert!(
            session.wait_for_screen_without("scroll fixture 9", Duration::from_secs(5))
                && session.wait_for_screen("scroll fixture", Duration::from_secs(5)),
            "PageUp did not show earlier conversation turns at {cols}x{rows}\n{}",
            session.output_tail()
        );
        session.send(b"\x1b[F"); // End: resume following the tail
        assert!(
            session.wait_for_screen("scroll fixture 9", Duration::from_secs(5)),
            "End did not return to the latest conversation turn at {cols}x{rows}\n{}",
            session.output_tail()
        );

        session.send(b"saved draft");
        assert!(session.wait_for_composer_text("saved draft", Duration::from_secs(5)));
        session.send(b"\x1b[70;6u"); // Ctrl-Shift-F
        assert!(session.wait_for_screen("FIND IN TRANSCRIPT", Duration::from_secs(5)));
        session.send(b"\x1b[200~HANDLED scroll fixture 1\x1b[201~");
        assert!(session.wait_for_screen("1/1 matches", Duration::from_secs(5)));
        session.send(b"\r");
        assert!(session.wait_for_screen_without("FIND IN TRANSCRIPT", Duration::from_secs(5)));
        assert!(session.wait_for_screen("handled scroll fixture 1", Duration::from_secs(5)));
        assert!(session.wait_for_composer_text("saved draft", Duration::from_secs(5)));
        session.send(b"\x1b[70;6u");
        assert!(session.wait_for_screen("HANDLED scroll fixture 1", Duration::from_secs(5)));
        assert!(session.wait_for_screen("1/1 matches", Duration::from_secs(5)));

        session.kill();
        let _ = std::fs::remove_dir_all(root);
    }
    let _ = std::fs::remove_file(fake_core);
}

#[test]
fn first_message_queues_while_core_is_starting() {
    if std::env::var("GLASS_E2E").ok().as_deref() != Some("1") {
        return;
    }
    let root = workspace_root();
    let fixture_state = root.join(".glass");
    std::fs::create_dir_all(&fixture_state).unwrap();
    std::fs::write(fixture_state.join("e2e-core-request-log"), "enabled").unwrap();
    let fake_core = fake_core_binary_with_mode("slow-start");
    let mut session = Session::start_with_core_binary(&binary(), &root, 100, 28, Some(&fake_core));

    assert!(session.wait_for("GLASS", Duration::from_secs(8)));
    assert!(
        session.wait_for("START HERE", Duration::from_secs(5)),
        "fresh Agent did not render its initial screen\n{}",
        session.output_tail()
    );
    assert!(
        session.wait_for("▌", Duration::from_secs(3)),
        "composer was not ready while Core was starting\n{}",
        session.output_tail()
    );
    let prompt = "first message while core starts";
    session.send_slowly(prompt.as_bytes(), Duration::from_millis(25));
    assert!(
        session.wait_for_composer_text(prompt, Duration::from_secs(3)),
        "first prompt was not retained while Core was starting\n{}",
        session.output_tail()
    );
    session.send(b"\r");
    let handshake_deadline = Instant::now() + Duration::from_secs(5);
    while !fixture_state.join("e2e-core-handshake-started").exists()
        && Instant::now() < handshake_deadline
    {
        std::thread::sleep(Duration::from_millis(25));
    }
    assert!(
        fixture_state.join("e2e-core-handshake-started").exists(),
        "fake Core did not enter its delayed initialization after the first send"
    );
    let registry_path = fixture_state.join("threads/registry.json");
    let settlement_deadline = Instant::now() + Duration::from_secs(30);
    let mut settled = false;
    while Instant::now() < settlement_deadline {
        if let Ok(registry) = std::fs::read(&registry_path).and_then(|bytes| {
            serde_json::from_slice::<serde_json::Value>(&bytes).map_err(std::io::Error::other)
        }) {
            settled = registry["threads"][0]["sendAttempts"][0]["status"] == "settled";
            if settled {
                break;
            }
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    assert!(
        settled,
        "queued first prompt did not settle after Core became ready\n{}",
        session.output_tail()
    );

    let requests = std::fs::read_to_string(fixture_state.join("e2e-core-requests.jsonl"))
        .expect("fake Core request log is present");
    let prompt_request = requests
        .lines()
        .filter_map(|line| serde_json::from_str::<serde_json::Value>(line).ok())
        .find(|request| request["method"] == "turn/prompt")
        .expect("fake Core received the first turn/prompt");
    assert_eq!(prompt_request["params"]["text"], prompt);

    session.kill();
    let _ = std::fs::remove_file(fake_core);
    let _ = std::fs::remove_dir_all(root);
}

#[test]
fn unavailable_core_send_shows_full_error_and_keeps_retry_draft() {
    if std::env::var("GLASS_E2E").ok().as_deref() != Some("1") {
        return;
    }
    let root = workspace_root();
    let missing_core = root.join("Glass Core is not ready");
    let mut session =
        Session::start_with_core_binary(&binary(), &root, 100, 28, Some(&missing_core));
    assert!(session.wait_for("GLASS", Duration::from_secs(8)));
    session.wait_for_agent_surface();
    assert!(
        session.wait_for("▌", Duration::from_secs(5)),
        "composer was not ready when Core needs setup\n{}",
        session.output_tail()
    );

    let prompt = "hello";
    session.send_slowly(prompt.as_bytes(), Duration::from_millis(30));
    assert!(session.wait_for_composer_text(prompt, Duration::from_secs(5)));
    session.send(b"\r");
    assert!(
        session.wait_for("Glass Core is not ready", Duration::from_secs(8)),
        "the full Core dispatch error was hidden behind the footer\n{}",
        session.output_tail()
    );
    assert!(
        session.wait_for("development conflict:", Duration::from_secs(3)),
        "failed send detail was not added to the conversation row\n{}",
        session.output_tail()
    );
    assert!(
        session.visible_output().contains("hello"),
        "failed prompt was not restored into the composer"
    );

    // The restored draft is an explicit retry of the same logical message.
    // Dispatching again must keep the pending entry singular; the state-level
    // retry test also verifies the client message ID remains unchanged.
    session.clear_output();
    session.send(b"\r");
    assert!(
        session.wait_for("Glass Core is not ready", Duration::from_secs(8)),
        "retry lost the actionable Core error\n{}",
        session.output_tail()
    );
    assert!(
        session.wait_for("development conflict:", Duration::from_secs(3)),
        "retry did not update the existing failed conversation row\n{}",
        session.output_tail()
    );
    session.kill();
    let _ = std::fs::remove_dir_all(root);
}

#[test]
fn spawned_resident_agent_dispatches_an_offline_prompt_from_the_composer() {
    if std::env::var("GLASS_E2E").ok().as_deref() != Some("1") {
        return;
    }
    let root = workspace_root();
    let _root_guard = TemporaryProjectGuard(root.clone());
    let fixture_state = root.join(".glass");
    std::fs::create_dir_all(&fixture_state).unwrap();
    std::fs::write(fixture_state.join("e2e-core-request-log"), "enabled").unwrap();
    let fake_core = fake_core_binary(&root);
    let launcher_dir = root.join("launcher");
    std::fs::create_dir_all(&launcher_dir).unwrap();
    let launcher = launcher_dir.join("glass");
    std::fs::hard_link(std::path::Path::new(&binary()), &launcher)
        .expect("link the exact Glass binary into the fixture launcher directory");
    let adjacent_core = launcher_dir.join("glass-core");
    std::fs::copy(&fake_core, &adjacent_core).expect("install fake Core beside Glass");
    let mut permissions = std::fs::metadata(&adjacent_core).unwrap().permissions();
    permissions.set_mode(0o755);
    std::fs::set_permissions(&adjacent_core, permissions).unwrap();
    let mut core_guard =
        FixtureChildGuard::new(root.join(".glass/agent-sessions/fixture-runtime-pid"));
    let mut session = Session::start(&launcher.display().to_string(), &root, 80, 24);
    assert!(session.wait_for("GLASS", Duration::from_secs(8)));
    session.wait_for_agent_surface();

    start_core_conversation(&mut session, "assistant", "offline task");
    let request_log =
        std::fs::read_to_string(fixture_state.join("e2e-core-requests.jsonl")).unwrap_or_default();
    assert!(
        root.join(".glass/agent-sessions/fixture-runtime-pid")
            .is_file()
            && !request_log.contains("\"method\":\"turn/prompt\""),
        "isolated fake Core must be live, with no prompt sent, before conversation rendering\n{request_log}"
    );
    assert!(
        session.wait_for_visible("agent-0002", Duration::from_secs(5)),
        "agent command did not create the resident session\n{}",
        session.output_tail()
    );
    send_ctrl_shift_t(&mut session);
    assert!(session.wait_for("PROJECT THREADS", Duration::from_secs(5)));
    assert!(
        session.wait_for("idle", Duration::from_secs(12)),
        "spawned agent never became ready\n{}",
        session.output_tail()
    );
    session.send(b"\r");
    assert!(session.wait_for_screen("CORE  ", Duration::from_secs(5)));
    session.clear_output();
    session.send_slowly(b"offline prompt round trip", Duration::from_millis(5));
    assert!(
        session.wait_for_composer_text("offline prompt round trip", Duration::from_secs(5)),
        "typed prompt was not visible before submission\n{}",
        session.output_tail()
    );
    session.send(b"\r");
    assert!(
        session.wait_for("handled offline prompt round trip", Duration::from_secs(5)),
        "coalesced streamed response never reached the transcript\n{}",
        session.output_tail()
    );
    let transcript = session.visible_output();
    assert!(
        !transcript.contains("fixture reasoning must remain internal"),
        "provider reasoning was rendered as visible conversation text\n{transcript}"
    );
    assert!(
        !transcript.contains("Agent playbook: inspect, write session todos"),
        "surface playbook leaked into the visible user message\n{transcript}"
    );
    let requests = std::fs::read_to_string(fixture_state.join("e2e-core-requests.jsonl"))
        .expect("fake Core request log is present");
    let prompt_request = requests
        .lines()
        .filter_map(|line| serde_json::from_str::<serde_json::Value>(line).ok())
        .find(|request| request["method"] == "turn/prompt")
        .expect("fake Core received a turn/prompt");
    assert_eq!(
        prompt_request["params"]["text"], "offline prompt round trip",
        "playbook context must not be injected into the human message body"
    );
    assert!(
        prompt_request["params"].get("context").is_none_or(
            |context| context.is_null() || context.as_array().is_some_and(Vec::is_empty)
        ),
        "Glass must relay the human message without injecting workspace or agent-mode context"
    );
    let registry_path = fixture_state.join("threads/registry.json");
    let deadline = Instant::now() + Duration::from_secs(8);
    let registry = loop {
        let registry: serde_json::Value =
            serde_json::from_slice(&std::fs::read(&registry_path).unwrap()).unwrap();
        if registry["threads"][0]["sendAttempts"][0]["status"] == "settled"
            || Instant::now() >= deadline
        {
            break registry;
        }
        session.settle(Duration::from_millis(100));
    };
    let attempts = registry["threads"][0]["sendAttempts"].as_array().unwrap();
    assert_eq!(attempts.len(), 1);
    assert_eq!(
        attempts[0]["status"], "settled",
        "attempt never settled: {registry}"
    );
    assert!(
        attempts[0]["engineRequestId"]
            .as_str()
            .is_some_and(|id| !id.is_empty())
    );
    assert!(
        attempts[0]["clientMessageId"]
            .as_str()
            .unwrap()
            .starts_with("chat-")
    );
    assert!(
        attempts[0]["text"]
            .as_str()
            .unwrap()
            .contains("offline prompt round trip")
    );
    session.kill();
    core_guard.terminate();
    let _ = std::fs::remove_file(fake_core);
}

#[test]
fn three_fake_core_tasks_complete_without_stealing_selected_thread() {
    if std::env::var("GLASS_E2E").ok().as_deref() != Some("1") {
        return;
    }
    let root = workspace_root();
    let fixture_state = root.join(".glass");
    std::fs::create_dir_all(&fixture_state).unwrap();
    std::fs::write(fixture_state.join("e2e-core-request-log"), "enabled").unwrap();
    std::fs::write(fixture_state.join("e2e-core-concurrency"), "enabled").unwrap();
    let fake_core = fake_core_binary(&root);
    let mut session = Session::start_with_core_binary(&binary(), &root, 100, 30, Some(&fake_core));
    assert!(session.wait_for("GLASS", Duration::from_secs(8)));
    session.wait_for_agent_surface();

    for (role, task, expected_id) in [
        ("alpha", "alpha task", "agent-0002"),
        ("beta", "beta task", "agent-0003"),
        ("gamma", "gamma task", "agent-0004"),
    ] {
        start_core_conversation(&mut session, role, task);
        assert!(
            session.wait_for(&format!("Spawned {expected_id}"), Duration::from_secs(5)),
            "resident agent {role} was not created\n{}",
            session.output_tail()
        );
        send_ctrl_shift_t(&mut session);
        assert!(session.wait_for_visible("PROJECT THREADS", Duration::from_secs(5)));
        let deadline = Instant::now() + Duration::from_secs(12);
        while !session
            .visible_output()
            .lines()
            .any(|line| line.contains(role) && line.contains("idle"))
            && Instant::now() < deadline
        {
            session.settle(Duration::from_millis(100));
        }
        assert!(
            session
                .visible_output()
                .lines()
                .any(|line| line.contains(role) && line.contains("idle")),
            "resident agent {role} never became idle\n{}",
            session.output_tail()
        );
        session.send(b"\x1b");
    }

    for (index, tag) in ["alpha-job", "beta-job", "gamma-job"]
        .into_iter()
        .enumerate()
    {
        send_ctrl_shift_t(&mut session);
        assert!(session.wait_for("PROJECT THREADS", Duration::from_secs(5)));
        session.send(b"\x1b[H");
        session.send(&b"\x1b[B".repeat(index + 1));
        session.send(b"\r\r");
        assert!(session.wait_for_screen("CORE  ", Duration::from_secs(5)));
        session.send(tag.as_bytes());
        session.send(b"\r");
        let started = fixture_state.join(format!("e2e-core-started-{tag}"));
        let deadline = Instant::now() + Duration::from_secs(12);
        while !started.exists() && Instant::now() < deadline {
            session.settle(Duration::from_millis(50));
        }
        assert!(
            started.exists(),
            "fake Core did not start {tag}\n{}",
            session.output_tail()
        );
        let role = ["alpha", "beta", "gamma"][index];
        let draft = format!("{role} private draft");
        let cursor = draft.len() - "draft".len();
        session.send(draft.as_bytes());
        session.send(b"\x1b[D\x1b[D\x1b[D\x1b[D\x1b[D");
        wait_for_saved_thread_draft(
            &mut session,
            &fixture_state.join("threads/registry.json"),
            role,
            &draft,
            cursor,
        );
    }

    let registry_path = fixture_state.join("threads/registry.json");
    let deadline = Instant::now() + Duration::from_secs(8);
    let registry = loop {
        let registry: serde_json::Value =
            serde_json::from_slice(&std::fs::read(&registry_path).unwrap()).unwrap();
        let all_working = registry["threads"].as_array().is_some_and(|threads| {
            let threads = threads
                .iter()
                .filter(|thread| {
                    ["alpha", "beta", "gamma"]
                        .contains(&thread["role"].as_str().unwrap_or_default())
                })
                .collect::<Vec<_>>();
            threads.len() == 3
                && threads
                    .iter()
                    .all(|thread| thread["sendAttempts"][0]["status"] == "working")
        });
        if all_working || Instant::now() >= deadline {
            break registry;
        }
        session.settle(Duration::from_millis(100));
    };
    let threads = registry["threads"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|thread| {
            ["alpha", "beta", "gamma"].contains(&thread["role"].as_str().unwrap_or_default())
        })
        .collect::<Vec<_>>();
    assert_eq!(
        threads.len(),
        3,
        "three spawned agents need separate threads"
    );
    let mut client_ids = std::collections::BTreeSet::new();
    for (tag, role) in [
        ("alpha-job", "alpha"),
        ("beta-job", "beta"),
        ("gamma-job", "gamma"),
    ] {
        let thread = threads
            .iter()
            .find(|thread| thread["role"] == role)
            .unwrap_or_else(|| panic!("missing {role} thread: {registry}"));
        let attempts = thread["sendAttempts"].as_array().unwrap();
        assert_eq!(attempts.len(), 1, "each thread owns one active attempt");
        assert_eq!(
            attempts[0]["status"], "working",
            "{role} should still be gated"
        );
        assert!(attempts[0]["text"].as_str().unwrap().contains(tag));
        client_ids.insert(attempts[0]["clientMessageId"].as_str().unwrap().to_owned());
        assert!(
            attempts[0]["engineRequestId"]
                .as_str()
                .is_some_and(|id| !id.is_empty())
        );
        assert_eq!(
            attempts[0]["targetRunId"], thread["runs"][0]["runId"],
            "{role}'s attempt must target its own run"
        );
    }
    assert_eq!(
        client_ids.len(),
        3,
        "each message needs a distinct client ID"
    );

    let registry = wait_for_saved_thread_draft(
        &mut session,
        &registry_path,
        "gamma",
        "gamma private draft",
        "gamma private ".len(),
    );
    for (role, text, cursor) in [
        ("alpha", "alpha private draft", "alpha private ".len()),
        ("beta", "beta private draft", "beta private ".len()),
        ("gamma", "gamma private draft", "gamma private ".len()),
    ] {
        let thread = registry["threads"]
            .as_array()
            .unwrap()
            .iter()
            .find(|thread| thread["role"] == role)
            .unwrap();
        assert_eq!(
            thread["composerDraft"]["text"], text,
            "{role} owns its draft"
        );
        assert_eq!(
            thread["composerDraft"]["cursor"], cursor,
            "{role} owns its draft cursor"
        );
    }
    let gamma_view = session.visible_output();
    assert!(
        gamma_view.contains("gamma"),
        "gamma remains selected\n{gamma_view}"
    );

    session.buffer.clear();
    std::fs::write(fixture_state.join("e2e-core-release-alpha-job"), "release").unwrap();
    let alpha_completed = fixture_state.join("e2e-core-completed-alpha-job");
    let deadline = Instant::now() + Duration::from_secs(12);
    while !alpha_completed.exists() && Instant::now() < deadline {
        session.settle(Duration::from_millis(50));
    }
    assert!(
        alpha_completed.exists(),
        "alpha did not finish after release"
    );
    let deadline = Instant::now() + Duration::from_secs(8);
    let after_alpha_registry = loop {
        let registry: serde_json::Value =
            serde_json::from_slice(&std::fs::read(&registry_path).unwrap()).unwrap();
        let alpha_settled = registry["threads"].as_array().is_some_and(|threads| {
            threads
                .iter()
                .find(|thread| thread["role"] == "alpha")
                .is_some_and(|thread| thread["sendAttempts"][0]["status"] == "settled")
        });
        if alpha_settled || Instant::now() >= deadline {
            break registry;
        }
        session.settle(Duration::from_millis(100));
    };
    assert_eq!(
        after_alpha_registry["threads"]
            .as_array()
            .unwrap()
            .iter()
            .find(|thread| thread["role"] == "alpha")
            .unwrap()["sendAttempts"][0]["status"],
        "settled",
        "alpha must settle before its background completion is reviewed"
    );
    send_ctrl_shift_t(&mut session);
    assert!(session.wait_for_visible("PROJECT THREADS", Duration::from_secs(5)));
    let visible = session.visible_output();
    assert!(
        visible
            .lines()
            .any(|line| line.contains("▸") && line.contains("gamma")),
        "gamma must remain the selected project thread after alpha completes\n{visible}"
    );
    session.buffer.clear();
    session.send(b"\x1b");
    assert!(session.wait_for_visible("gamma-job", Duration::from_secs(5)));
    let gamma_after_alpha = session.visible_output();
    assert!(
        !gamma_after_alpha.contains("handled alpha-job"),
        "alpha's background response replaced the selected gamma conversation\n{gamma_after_alpha}"
    );
    assert!(
        gamma_after_alpha.contains("gamma-job"),
        "Escape from the picker must return to gamma's conversation\n{gamma_after_alpha}"
    );
    let registry: serde_json::Value =
        serde_json::from_slice(&std::fs::read(&registry_path).unwrap()).unwrap();
    for (role, text, cursor) in [
        ("alpha", "alpha private draft", "alpha private ".len()),
        ("beta", "beta private draft", "beta private ".len()),
        ("gamma", "gamma private draft", "gamma private ".len()),
    ] {
        let thread = registry["threads"]
            .as_array()
            .unwrap()
            .iter()
            .find(|thread| thread["role"] == role)
            .unwrap();
        assert_eq!(
            thread["composerDraft"]["text"], text,
            "{role} draft after background completion"
        );
        assert_eq!(
            thread["composerDraft"]["cursor"], cursor,
            "{role} cursor after background completion"
        );
    }
    let alpha_thread = registry["threads"]
        .as_array()
        .unwrap()
        .iter()
        .find(|thread| thread["role"] == "alpha")
        .unwrap();
    let gamma_thread = registry["threads"]
        .as_array()
        .unwrap()
        .iter()
        .find(|thread| thread["role"] == "gamma")
        .unwrap();
    assert_eq!(alpha_thread["sendAttempts"][0]["status"], "settled");
    assert!(
        alpha_thread["sendAttempts"][0]["text"]
            .as_str()
            .unwrap()
            .contains("alpha-job")
    );
    assert_eq!(gamma_thread["sendAttempts"][0]["status"], "working");
    assert!(
        gamma_thread["sendAttempts"][0]["text"]
            .as_str()
            .unwrap()
            .contains("gamma-job")
    );

    session.buffer.clear();
    select_project_thread(&mut session, 3, 1);
    let alpha_view = session.visible_output();
    assert!(
        alpha_view.contains("alpha-job"),
        "the completed alpha conversation remains selectable\n{alpha_view}"
    );
    verify_selected_thread_draft_cursor(
        &mut session,
        &registry_path,
        "alpha",
        "alpha private draft",
        "alpha private ".len(),
    );
    session.buffer.clear();
    select_project_thread(&mut session, 1, 2);
    let beta_view = session.visible_output();
    assert!(
        beta_view.contains("beta-job"),
        "beta is selected\n{beta_view}"
    );
    verify_selected_thread_draft_cursor(
        &mut session,
        &registry_path,
        "beta",
        "beta private draft",
        "beta private ".len(),
    );
    session.buffer.clear();
    select_project_thread(&mut session, 2, 3);
    let gamma_view = session.visible_output();
    assert!(
        gamma_view.contains("gamma-job"),
        "gamma is selected again\n{gamma_view}"
    );
    verify_selected_thread_draft_cursor(
        &mut session,
        &registry_path,
        "gamma",
        "gamma private draft",
        "gamma private ".len(),
    );
    let registry: serde_json::Value =
        serde_json::from_slice(&std::fs::read(&registry_path).unwrap()).unwrap();
    for (role, text, cursor) in [
        ("alpha", "alpha private draft", "alpha private ".len()),
        ("beta", "beta private draft", "beta private ".len()),
        ("gamma", "gamma private draft", "gamma private ".len()),
    ] {
        let thread = registry["threads"]
            .as_array()
            .unwrap()
            .iter()
            .find(|thread| thread["role"] == role)
            .unwrap();
        assert_eq!(
            thread["composerDraft"]["text"], text,
            "{role} draft ownership"
        );
        assert_eq!(
            thread["composerDraft"]["cursor"], cursor,
            "{role} cursor ownership"
        );
    }
    for tag in ["beta-job", "gamma-job"] {
        std::fs::write(
            fixture_state.join(format!("e2e-core-release-{tag}")),
            "release",
        )
        .unwrap();
    }
    for tag in ["beta-job", "gamma-job"] {
        let completed = fixture_state.join(format!("e2e-core-completed-{tag}"));
        let deadline = Instant::now() + Duration::from_secs(12);
        while !completed.exists() && Instant::now() < deadline {
            session.settle(Duration::from_millis(50));
        }
        assert!(completed.exists(), "{tag} did not complete after release");
    }
    let deadline = Instant::now() + Duration::from_secs(8);
    let registry = loop {
        let registry: serde_json::Value =
            serde_json::from_slice(&std::fs::read(&registry_path).unwrap()).unwrap();
        let all_settled = registry["threads"].as_array().is_some_and(|threads| {
            let threads = threads
                .iter()
                .filter(|thread| {
                    ["alpha", "beta", "gamma"]
                        .contains(&thread["role"].as_str().unwrap_or_default())
                })
                .collect::<Vec<_>>();
            threads.len() == 3
                && threads
                    .iter()
                    .all(|thread| thread["sendAttempts"][0]["status"] == "settled")
        });
        if all_settled || Instant::now() >= deadline {
            break registry;
        }
        session.settle(Duration::from_millis(100));
    };
    for thread in registry["threads"].as_array().unwrap() {
        if thread["role"] == "assistant" {
            assert_eq!(thread["sendAttempts"].as_array().unwrap().len(), 0);
            continue;
        }
        assert_eq!(thread["sendAttempts"][0]["status"], "settled", "{registry}");
    }
    session.kill();
    let _ = std::fs::remove_file(fake_core);
    let _ = std::fs::remove_dir_all(root);
}

#[test]
fn task_scheduler_threads_keep_task_identity_drafts_and_background_focus() {
    if std::env::var("GLASS_E2E").ok().as_deref() != Some("1") {
        return;
    }
    let root = workspace_root();
    // The task's default verification runs Cargo. Give it an actual target
    // so completion tests the scheduler rather than a missing-target failure.
    std::fs::create_dir_all(root.join("src")).unwrap();
    std::fs::write(
        root.join("src/lib.rs"),
        "pub fn fixture_ready() -> bool { true }\n",
    )
    .unwrap();
    let fixture_state = root.join(".glass");
    std::fs::create_dir_all(&fixture_state).unwrap();
    std::fs::write(fixture_state.join("e2e-core-request-log"), "enabled").unwrap();
    std::fs::write(fixture_state.join("e2e-core-concurrency"), "enabled").unwrap();
    let fake_core = fake_core_binary(&root);
    let mut session = Session::start_with_core_binary(&binary(), &root, 120, 50, Some(&fake_core));
    assert!(session.wait_for("GLASS", Duration::from_secs(8)));
    session.wait_for_agent_surface();

    for (title, tag) in [
        ("Alpha", "alpha-job"),
        ("Beta", "beta-job"),
        ("Gamma", "gamma-job"),
    ]
    .into_iter()
    {
        complete_glass_action(
            &mut session,
            "glass create task",
            "Create task",
            "task create TITLE PROMPT",
            &format!("{title} {tag}"),
        );
        assert!(
            session.wait_for_screen("one-use confirmation required", Duration::from_secs(5)),
            "task creation did not request its normal one-use confirmation\n{}",
            session.output_tail()
        );
        session.send(b"y");
        assert!(
            session.wait_for("glass.task.create", Duration::from_secs(8)),
            "task creation did not reach the workspace scheduler\n{}",
            session.output_tail()
        );
        let started = fixture_state.join(format!("e2e-core-started-{tag}"));
        let deadline = Instant::now() + Duration::from_secs(15);
        while !started.exists() && Instant::now() < deadline {
            session.settle(Duration::from_millis(50));
        }
        assert!(
            started.exists(),
            "TaskScheduler did not start task {tag}\n{}",
            session.output_tail()
        );
    }

    let registry_path = fixture_state.join("threads/registry.json");
    send_alt_digit(&mut session, b'1');
    assert!(session.wait_for_screen("CORE  ", Duration::from_secs(5)));
    let mut last_selected = 0;
    for (index, (task_id, title, tag, draft)) in [
        ("task-0001", "Alpha", "alpha-job", "alpha task draft"),
        ("task-0002", "Beta", "beta-job", "beta task draft"),
        ("task-0003", "Gamma", "gamma-job", "gamma task draft"),
    ]
    .into_iter()
    .enumerate()
    {
        let index = index + 1;
        send_ctrl_shift_t(&mut session);
        assert!(
            session.wait_for_visible("PROJECT THREADS", Duration::from_secs(5)),
            "project thread picker did not open from the Agent surface\n{}",
            session.output_tail()
        );
        if index < last_selected {
            session.send(&b"\x1b[A".repeat(last_selected - index));
        } else if index > last_selected {
            session.send(&b"\x1b[B".repeat(index - last_selected));
        }
        let picker = session.visible_output();
        let label = format!("developer · {task_id} · {title}");
        assert!(
            picker.lines().any(|line| line.contains(&label)),
            "project thread picker must show task identity {label}\n{picker}"
        );
        session.send(b"\r");
        assert!(session.wait_for_screen("CORE  ", Duration::from_secs(5)));
        last_selected = index;
        let conversation = session.visible_output();
        assert!(
            conversation.contains(tag),
            "selected task prompt should be visible\n{conversation}"
        );
        session.send(draft.as_bytes());
        session.send(b"\x1b[D\x1b[D\x1b[D\x1b[D\x1b[D");

        let deadline = Instant::now() + Duration::from_secs(8);
        let registry = loop {
            let registry: serde_json::Value =
                serde_json::from_slice(&std::fs::read(&registry_path).unwrap()).unwrap();
            let has_draft = registry["threads"].as_array().is_some_and(|threads| {
                threads.iter().any(|thread| {
                    thread["composerDraft"]["text"] == draft
                        && thread["composerDraft"]["cursor"] == draft.len() - 5
                })
            });
            if has_draft || Instant::now() >= deadline {
                break registry;
            }
            session.settle(Duration::from_millis(100));
        };
        assert!(
            registry["threads"].as_array().is_some_and(|threads| {
                threads.iter().any(|thread| {
                    thread["composerDraft"]["text"] == draft
                        && thread["composerDraft"]["cursor"] == draft.len() - 5
                })
            }),
            "task thread did not persist its draft and cursor: {registry}"
        );
    }

    // Verify the scheduler's assignment projection and all three durable
    // conversation records while gamma remains selected.
    session.send(b"\x1b");
    session.send(b"\x0b");
    session.send_slowly(b"view tasks\r", Duration::from_millis(20));
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        let visible = session.visible_output();
        let all_running = [
            ("task-0001", "Alpha", "agent-0002"),
            ("task-0002", "Beta", "agent-0003"),
            ("task-0003", "Gamma", "agent-0004"),
        ]
        .into_iter()
        .all(|(id, title, agent)| {
            visible.lines().any(|line| {
                let compact = line
                    .chars()
                    .filter(|character| !character.is_whitespace())
                    .collect::<String>();
                compact.contains(id)
                    && compact.contains("running")
                    && compact.contains(&title.replace(' ', ""))
            }) && visible.contains(agent)
        });
        if all_running || Instant::now() >= deadline {
            assert!(all_running, "task snapshots are missing:\n{visible}");
            break;
        }
        session.settle(Duration::from_millis(100));
    }
    let registry: serde_json::Value =
        serde_json::from_slice(&std::fs::read(&registry_path).unwrap()).unwrap();
    let threads = registry["threads"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|thread| thread["role"] == "developer")
        .collect::<Vec<_>>();
    assert_eq!(threads.len(), 3, "one durable thread per scheduled task");
    assert!(threads.iter().all(|thread| thread["role"] == "developer"));
    let mut thread_ids = std::collections::BTreeSet::new();
    let mut draft_threads = std::collections::BTreeMap::new();
    for draft in ["alpha task draft", "beta task draft", "gamma task draft"] {
        let thread = threads
            .iter()
            .find(|thread| thread["composerDraft"]["text"] == draft)
            .unwrap_or_else(|| panic!("missing durable task-thread draft {draft}: {registry}"));
        let thread_id = thread["threadId"].as_str().unwrap().to_owned();
        thread_ids.insert(thread_id.clone());
        draft_threads.insert(draft, thread_id);
        assert_eq!(thread["runs"].as_array().unwrap().len(), 1);
    }
    assert_eq!(
        thread_ids.len(),
        3,
        "task assignments use distinct durable threads"
    );
    send_alt_digit(&mut session, b'1');
    assert!(session.wait_for_screen("CORE  ", Duration::from_secs(5)));
    let mut previous_selection = 3;
    for (target, tag, draft) in [
        (1, "alpha-job", "alpha task draft"),
        (2, "beta-job", "beta task draft"),
        (3, "gamma-job", "gamma task draft"),
    ] {
        select_project_thread(&mut session, previous_selection, target);
        previous_selection = target;
        let cursor = draft.len() - 5;
        let (draft_before_cursor, draft_after_cursor) = draft.split_at(cursor);
        assert!(
            session.wait_for_visible(draft_before_cursor, Duration::from_secs(5)),
            "restored composer draft prefix {draft_before_cursor} should be visible\n{}",
            session.output_tail()
        );
        let visible = session.visible_output();
        assert!(
            visible.contains(tag),
            "selected task {tag} should be visible\n{visible}"
        );
        assert!(
            visible.contains(draft_before_cursor) && visible.contains(draft_after_cursor),
            "restored composer draft around its cursor should be visible\n{visible}"
        );

        let mut inserted = draft.to_owned();
        inserted.insert(cursor, 'X');
        session.send(b"X");
        let thread_id = draft_threads[draft].as_str();
        wait_for_saved_thread_draft_id(
            &mut session,
            &registry_path,
            thread_id,
            &inserted,
            cursor + 1,
        );
        session.send(b"\x7f");
        wait_for_saved_thread_draft_id(&mut session, &registry_path, thread_id, draft, cursor);
        session.send(b"\x1b");
    }
    assert_eq!(
        previous_selection, 3,
        "gamma remains selected before alpha release"
    );
    // Release alpha only. Task completion is observed through the task surface;
    // gamma remains selected in the project-thread picker and conversation.
    session.buffer.clear();
    std::fs::write(fixture_state.join("e2e-core-release-alpha-job"), "release").unwrap();
    let alpha_completed = fixture_state.join("e2e-core-completed-alpha-job");
    let deadline = Instant::now() + Duration::from_secs(12);
    while !alpha_completed.exists() && Instant::now() < deadline {
        session.settle(Duration::from_millis(50));
    }
    assert!(
        alpha_completed.exists(),
        "alpha task did not settle after release"
    );
    session.settle(Duration::from_millis(500));
    let deadline = Instant::now() + Duration::from_secs(10);
    let settled = loop {
        session.send(b"\x0b");
        session.send_slowly(b"view tasks\r", Duration::from_millis(20));
        session.settle(Duration::from_millis(300));
        if session.wait_for_visible("task-0001", Duration::from_secs(2)) {
            let visible = session.visible_output();
            if visible.contains("succeeded") || Instant::now() >= deadline {
                break visible;
            }
        }
        if Instant::now() >= deadline {
            panic!(
                "alpha task did not reach succeeded state\n{}",
                session.output_tail()
            );
        }
    };
    assert!(
        settled.contains("succeeded"),
        "settled-task verification should report alpha completion\n{settled}"
    );
    assert!(settled.contains("Alpha") && settled.contains("agent-0002"));
    for (id, title, agent) in [
        ("task-0002", "Beta", "agent-0003"),
        ("task-0003", "Gamma", "agent-0004"),
    ] {
        assert!(
            settled.lines().any(|line| {
                let compact = line
                    .chars()
                    .filter(|character| !character.is_whitespace())
                    .collect::<String>();
                compact.contains(id)
                    && compact.contains("running")
                    && compact.contains(&title.replace(' ', ""))
            }) && settled.contains(agent),
            "{id} should remain running on {agent}\n{settled}"
        );
    }

    send_alt_digit(&mut session, b'1');
    assert!(session.wait_for_screen("CORE  ", Duration::from_secs(5)));
    assert!(
        session.visible_output().contains("gamma-job"),
        "gamma should remain the selected conversation while task snapshots refresh\n{}",
        session.visible_output()
    );
    send_ctrl_shift_t(&mut session);
    assert!(session.wait_for_visible("PROJECT THREADS", Duration::from_secs(5)));
    let picker = session.visible_output();
    assert!(
        picker
            .lines()
            .any(|line| line.contains("▸") && line.contains("task-0003") && line.contains("Gamma")),
        "gamma must stay selected after alpha completed in the background\n{picker}"
    );
    session.send(b"\x1b");
    assert!(session.wait_for_visible("gamma-job", Duration::from_secs(5)));
    let gamma_view = session.visible_output();
    assert!(
        gamma_view.contains("gamma-job"),
        "gamma conversation stays focused\n{gamma_view}"
    );
    assert!(
        !gamma_view.contains("handled alpha-job"),
        "alpha response stole gamma focus\n{gamma_view}"
    );
    let registry: serde_json::Value =
        serde_json::from_slice(&std::fs::read(&registry_path).unwrap()).unwrap();
    for (tag, draft) in [
        ("alpha-job", "alpha task draft"),
        ("beta-job", "beta task draft"),
        ("gamma-job", "gamma task draft"),
    ] {
        let thread = registry["threads"]
            .as_array()
            .unwrap()
            .iter()
            .find(|thread| thread["composerDraft"]["text"] == draft)
            .unwrap();
        assert_eq!(thread["composerDraft"]["cursor"], draft.len() - 5);
        let expected_classification = if tag == "alpha-job" {
            "completed"
        } else {
            "working"
        };
        assert_eq!(thread["runs"][0]["classification"], expected_classification);
        assert!(
            thread["runs"][0]["runId"]
                .as_str()
                .is_some_and(|id| !id.is_empty()),
            "{tag} needs a durable run identity"
        );
    }
    session.kill();
    let _ = std::fs::remove_file(fake_core);
    let _ = std::fs::remove_dir_all(root);
}

#[test]
fn follow_up_queue_edits_persist_without_automatic_dispatch() {
    if std::env::var("GLASS_E2E").ok().as_deref() != Some("1") {
        return;
    }
    let root = workspace_root();
    let fixture_state = root.join(".glass");
    std::fs::create_dir_all(&fixture_state).unwrap();
    std::fs::write(fixture_state.join("e2e-core-request-log"), "enabled").unwrap();
    let fake_core = fake_core_binary(&root);
    let mut session = Session::start_with_core_binary(&binary(), &root, 100, 30, Some(&fake_core));
    assert!(session.wait_for("GLASS", Duration::from_secs(8)));
    session.wait_for_agent_surface();

    start_core_conversation(&mut session, "queue-owner", "queue persistence");
    assert!(
        session.wait_for_screen("Spawned agent-0002", Duration::from_secs(5)),
        "queue-owner agent did not spawn\n{}",
        session.output_tail()
    );
    send_ctrl_shift_t(&mut session);
    assert!(session.wait_for("PROJECT THREADS", Duration::from_secs(5)));
    assert!(session.wait_for("queue-owner", Duration::from_secs(5)));
    session.send(b"\r\r");
    assert!(session.wait_for_screen("CORE  ", Duration::from_secs(5)));

    session.send(b"\x11"); // Ctrl-Q opens this thread's follow-up queue.
    assert!(session.wait_for("THREAD FOLLOW-UP QUEUE", Duration::from_secs(5)));
    session.send(b"a");
    session.send(b"first queued follow-up");
    session.send(b"\r");
    assert!(session.wait_for("first queued follow-up", Duration::from_secs(5)));
    session.send(b"a");
    session.send(b"second queued follow-up");
    session.send(b"\r");
    assert!(session.wait_for("second queued follow-up", Duration::from_secs(5)));
    session.send(b"e");
    session.send(&[0x7f; 23]); // Remove the existing row text with Backspace.
    session.send(b"edited queued follow-up");
    session.send(b"\r");
    assert!(
        session.wait_for("edited queued follow-up", Duration::from_secs(5)),
        "queue row did not render after edit\n{}",
        session.output_tail()
    );

    // Reorder the second row ahead of the first, then remove the old first row.
    session.send(b"<");
    session.send(b"j");
    session.send(b"d");
    let registry_path = fixture_state.join("threads/registry.json");
    let deadline = Instant::now() + Duration::from_secs(8);
    let registry = loop {
        let registry: serde_json::Value =
            serde_json::from_slice(&std::fs::read(&registry_path).unwrap()).unwrap();
        let queue = registry["threads"][0]["followUpQueue"].as_array();
        if queue.is_some_and(|entries| entries.len() == 1) || Instant::now() >= deadline {
            break registry;
        }
        session.settle(Duration::from_millis(100));
    };
    let queue = registry["threads"][0]["followUpQueue"]
        .as_array()
        .expect("queue persists in the owning thread record");
    assert_eq!(
        queue.len(),
        1,
        "only the retained row should remain: {registry}"
    );
    assert_eq!(queue[0]["text"], "edited queued follow-up");
    assert_eq!(queue[0]["mode"], "followUp");
    assert_eq!(queue[0]["state"], "ready");

    // Queue edits are local preparation. Only Enter on a selected ready row dispatches.
    let requests = std::fs::read_to_string(fixture_state.join("e2e-core-requests.jsonl"))
        .expect("fake Core request log is present");
    assert!(
        !requests.lines().any(|line| {
            serde_json::from_str::<serde_json::Value>(line)
                .ok()
                .is_some_and(|request| {
                    request["method"] == "turn/prompt"
                        && request["params"]["text"] == "edited queued follow-up"
                })
        }),
        "editing a queue must not dispatch a prompt"
    );
    session.settle(Duration::from_millis(300));
    session.send(b"\r");
    assert!(
        session.wait_for("awaiting acknowledgement", Duration::from_secs(8))
            || session.wait_for_screen(
                "accepted · edited queued follow-up",
                Duration::from_millis(100)
            ),
        "explicit Enter did not begin delivery\n{}",
        session.output_tail()
    );
    let deadline = Instant::now() + Duration::from_secs(10);
    let registry = loop {
        let registry: serde_json::Value =
            serde_json::from_slice(&std::fs::read(&registry_path).unwrap()).unwrap();
        if registry["threads"][0]["followUpQueue"][0]["state"] == "accepted"
            || Instant::now() >= deadline
        {
            break registry;
        }
        session.settle(Duration::from_millis(100));
    };
    assert_eq!(
        registry["threads"][0]["followUpQueue"][0]["state"], "accepted",
        "the row should change only after a positive send acknowledgement: {registry}"
    );
    let requests = std::fs::read_to_string(fixture_state.join("e2e-core-requests.jsonl"))
        .expect("fake Core request log is present");
    assert!(
        requests.lines().any(|line| {
            serde_json::from_str::<serde_json::Value>(line)
                .ok()
                .is_some_and(|request| {
                    request["method"] == "turn/prompt"
                        && request["params"]["text"] == "edited queued follow-up"
                })
        }),
        "explicit dispatch did not reach the owning Core session"
    );
    session.kill();
    let _ = std::fs::remove_file(fake_core);
    let _ = std::fs::remove_dir_all(root);
}

#[test]
fn managed_worktree_task_creation_starts_core_in_the_recorded_checkout() {
    if std::env::var("GLASS_E2E").ok().as_deref() != Some("1") {
        return;
    }
    let root = git_workspace_root();
    let fake_core = fake_core_binary_with_mode("managed-worktree");
    let mut session = Session::start_with_core_binary(&binary(), &root, 100, 30, Some(&fake_core));
    session.wait_for_agent_surface();
    complete_glass_action(
        &mut session,
        "glass create isolated task",
        "Create isolated task",
        "task create-isolated TITLE PROMPT",
        "Isolated inspect the checkout",
    );
    assert!(session.wait_for_screen("one-use confirmation required", Duration::from_secs(5)));
    session.send(b"y");
    assert!(
        session.wait_for("worktree ready", Duration::from_secs(10)),
        "managed worktree never became ready\n{}",
        session.output_tail()
    );

    let checkpoint = root.join(".glass/tasks/scheduler.json");
    let document: serde_json::Value =
        serde_json::from_slice(&std::fs::read(checkpoint).unwrap()).unwrap();
    let task = &document["tasks"][0]["snapshot"];
    let path = std::path::PathBuf::from(task["worktree"].as_str().unwrap());
    assert_eq!(task["managedWorktree"]["state"], "ready");
    assert!(path.starts_with(root.join(".glass/worktrees/managed-tasks")));
    assert_eq!(
        std::fs::read_to_string(path.join("a-first.txt")).unwrap(),
        "before\n"
    );
    assert_eq!(
        std::fs::read_to_string(root.join("a-first.txt")).unwrap(),
        "before\na-first change\n"
    );

    let log = root.join(".glass/agent-sessions/fixture-requests.jsonl");
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        let requests = std::fs::read_to_string(&log).unwrap_or_default();
        if let Some(request) = requests
            .lines()
            .filter_map(|line| serde_json::from_str::<serde_json::Value>(line).ok())
            .find(|request| {
                request["method"] == "session/new"
                    && request["params"]["cwd"].as_str() == path.to_str()
            })
        {
            assert_eq!(request["params"]["toolMode"], "local");
            assert_eq!(request["params"]["tools"], serde_json::json!([]));
            break;
        }
        assert!(
            Instant::now() < deadline,
            "Core did not start in the task worktree\n{}",
            session.output_tail()
        );
        session.settle(Duration::from_millis(100));
    }
    session.kill();
    let _ = std::fs::remove_file(fake_core);
    let _ = std::fs::remove_dir_all(root);
}

#[test]
fn task_thread_queue_restart_requires_explicit_core_recovery() {
    if std::env::var("GLASS_E2E").ok().as_deref() != Some("1") {
        return;
    }
    let root = workspace_root();
    let fixture_state = root.join(".glass");
    let data_home = root.join(".glass/xdg-data");
    std::fs::create_dir_all(&fixture_state).unwrap();
    std::fs::write(fixture_state.join("e2e-core-request-log"), "enabled").unwrap();
    std::fs::write(fixture_state.join("e2e-core-task-recovery-gate"), "enabled").unwrap();
    std::fs::write(fixture_state.join("e2e-core-unique-session-ids"), "enabled").unwrap();
    let fake_core = fake_core_binary(&root);
    let mut fixture_child =
        FixtureChildGuard::new(fixture_state.join("e2e-core-task-recovery-pid"));
    let mut resumed_fixture_child =
        FixtureChildGuard::new(fixture_state.join("e2e-core-task-recovery-resumed-pid"));
    let mut session = Session::start_with_data_home_options(
        &binary(),
        &root,
        100,
        30,
        Some(&fake_core),
        Some(&data_home),
    );
    assert!(session.wait_for("GLASS", Duration::from_secs(8)));
    session.wait_for_agent_surface();

    complete_glass_action(
        &mut session,
        "glass create task",
        "Create task",
        "task create TITLE PROMPT",
        "Recovery issue64-task-recovery-prompt",
    );
    assert!(session.wait_for_screen("one-use confirmation required", Duration::from_secs(5)));
    session.send(b"y");
    assert!(session.wait_for("glass.task.create", Duration::from_secs(8)));
    let old_turn_started = fixture_state.join("e2e-core-task-recovery-started");
    let deadline = Instant::now() + Duration::from_secs(15);
    while !old_turn_started.exists() && Instant::now() < deadline {
        session.settle(Duration::from_millis(50));
    }
    assert!(
        old_turn_started.exists(),
        "fake Core did not hold the task prompt open\n{}",
        session.output_tail()
    );

    let scheduler_path = fixture_state.join("tasks/scheduler.json");
    let thread_registry_path = fixture_state.join("threads/registry.json");
    let initial_scheduler: serde_json::Value =
        serde_json::from_slice(&std::fs::read(&scheduler_path).unwrap()).unwrap();
    let initial_task = &initial_scheduler["tasks"][0]["snapshot"];
    assert_eq!(initial_task["id"], "task-0001");
    assert_eq!(initial_task["state"], "running");
    let old_agent_id = initial_task["assignedAgent"].as_str().unwrap().to_owned();
    let initial_threads: serde_json::Value =
        serde_json::from_slice(&std::fs::read(&thread_registry_path).unwrap()).unwrap();
    assert_eq!(initial_threads["threads"].as_array().unwrap().len(), 2);
    let old_thread = &initial_threads["threads"][1];
    let old_thread_id = old_thread["threadId"].as_str().unwrap().to_owned();
    let old_run_id = old_thread["runs"][0]["runId"].as_str().unwrap().to_owned();
    let old_core_session_id = old_thread["runs"][0]["coreSessionId"]
        .as_str()
        .unwrap()
        .to_owned();
    let old_process_id =
        std::fs::read_to_string(fixture_state.join("e2e-core-task-recovery-pid")).unwrap();
    assert_eq!(
        old_core_session_id,
        format!("fixture-session-{}", old_process_id.trim())
    );

    // Persist a real queue row through the selected task thread's queue UI.
    send_alt_digit(&mut session, b'1');
    assert!(session.wait_for_screen("CORE  ", Duration::from_secs(5)));
    send_ctrl_shift_t(&mut session);
    assert!(session.wait_for("PROJECT THREADS", Duration::from_secs(5)));
    assert!(session.wait_for("task-0001 · Recovery", Duration::from_secs(5)));
    session.send(b"\x1b[H\x1b[B");
    session.send(b"\r");
    assert!(session.wait_for_screen("CORE  ", Duration::from_secs(5)));
    session.send(b"\x11");
    assert!(session.wait_for("THREAD FOLLOW-UP QUEUE", Duration::from_secs(5)));
    assert!(session.wait_for("No queued follow-ups", Duration::from_secs(5)));
    session.send(b"a");
    assert!(
        session.wait_for("EDIT FOLLOW-UP", Duration::from_secs(5)),
        "queue add did not open its editor\n{}",
        session.output_tail()
    );
    session.send(b"queued recovery follow-up");
    session.send(b"\r");
    let deadline = Instant::now() + Duration::from_secs(8);
    let queued = loop {
        let registry: serde_json::Value =
            serde_json::from_slice(&std::fs::read(&thread_registry_path).unwrap()).unwrap();
        let row = registry["threads"][1]["followUpQueue"][0].clone();
        if row["text"] == "queued recovery follow-up"
            && row["targetRunId"] == old_run_id
            && row["state"] == "ready"
        {
            break registry;
        }
        assert!(
            Instant::now() < deadline,
            "task queue row did not persist against its initial RunId: {registry}"
        );
        session.settle(Duration::from_millis(100));
    };
    let old_queue_entry_id = queued["threads"][1]["followUpQueue"][0]["entryId"]
        .as_str()
        .unwrap()
        .to_owned();
    session.send(b"\x1b");
    session.kill();
    fixture_child.terminate();
    let _ = std::fs::remove_file(fixture_state.join("e2e-core-task-recovery-gate"));

    let mut reopened = Session::start_with_data_home_options(
        &binary(),
        &root,
        100,
        30,
        Some(&fake_core),
        Some(&data_home),
    );
    assert!(reopened.wait_for("GLASS", Duration::from_secs(8)));

    let recovered_scheduler: serde_json::Value =
        serde_json::from_slice(&std::fs::read(&scheduler_path).unwrap()).unwrap();
    let recovered_task = &recovered_scheduler["tasks"][0]["snapshot"];
    assert_eq!(recovered_task["state"], "paused");
    assert_eq!(recovered_task["recoveryPending"], true);
    assert_eq!(recovered_task["assignedAgent"], old_agent_id);

    let recovered_threads: serde_json::Value =
        serde_json::from_slice(&std::fs::read(&thread_registry_path).unwrap()).unwrap();
    assert_eq!(recovered_threads["threads"].as_array().unwrap().len(), 2);
    let recovered_old_thread = &recovered_threads["threads"][1];
    assert_eq!(recovered_old_thread["threadId"], old_thread_id);
    assert_eq!(recovered_old_thread["runs"][0]["runId"], old_run_id);
    assert_eq!(
        recovered_old_thread["runs"][0]["coreSessionId"],
        old_core_session_id
    );
    assert_eq!(recovered_old_thread["runs"][0]["classification"], "working");
    assert_eq!(
        recovered_old_thread["followUpQueue"][0]["entryId"],
        old_queue_entry_id
    );
    assert_eq!(
        recovered_old_thread["followUpQueue"][0]["targetRunId"],
        old_run_id
    );
    assert_eq!(recovered_old_thread["followUpQueue"][0]["state"], "ready");

    // Assert the scheduler's persisted AgentId still joins to the recovered
    // thread before allowing task recovery to create another assignment.
    send_ctrl_shift_t(&mut reopened);
    assert!(reopened.wait_for("PROJECT THREADS", Duration::from_secs(5)));
    assert!(
        reopened.wait_for("developer · task-0001 · Recovery", Duration::from_secs(5)),
        "reconstructed AgentRegistry ID did not join to the recovered task assignment\n{}",
        reopened.output_tail()
    );
    assert!(reopened.wait_for("recovery pending", Duration::from_secs(5)));
    reopened.send(b"\x1b[H\x1b[B");
    reopened.send(b"\r");
    assert!(reopened.wait_for_screen("CORE  ", Duration::from_secs(5)));

    // Keep the interrupted conversation queue pinned to its original RunId.
    // Task resume below must not implicitly retarget or dispatch it.
    reopened.send(b"\x11");
    assert!(reopened.wait_for("THREAD FOLLOW-UP QUEUE", Duration::from_secs(5)));
    assert!(reopened.wait_for("queued recovery follow-up", Duration::from_secs(5)));
    let requests_path = fixture_state.join("e2e-core-requests.jsonl");
    let prompt_count = |requests: &str| {
        requests
            .lines()
            .filter_map(|line| serde_json::from_str::<serde_json::Value>(line).ok())
            .filter(|request| request["method"] == "turn/prompt")
            .count()
    };
    let requests_before_task_resume = std::fs::read_to_string(&requests_path).unwrap();
    assert_eq!(prompt_count(&requests_before_task_resume), 1);
    assert!(
        !requests_before_task_resume.contains("queued recovery follow-up"),
        "restart replayed the queued follow-up"
    );
    let queue_before_task_resume: serde_json::Value =
        serde_json::from_slice(&std::fs::read(&thread_registry_path).unwrap()).unwrap();
    assert_eq!(
        queue_before_task_resume["threads"][1]["followUpQueue"][0]["targetRunId"],
        old_run_id
    );
    assert_eq!(
        queue_before_task_resume["threads"][1]["followUpQueue"][0]["entryId"],
        old_queue_entry_id
    );
    assert_eq!(
        queue_before_task_resume["threads"][1]["followUpQueue"][0]["state"],
        "ready"
    );
    reopened.send(b"\x1b");

    // Explicit task recovery must produce one new worker, Core session, and
    // prompt request, without touching the old thread's queue.
    std::fs::write(
        fixture_state.join("e2e-core-task-recovery-resumed"),
        "enabled",
    )
    .unwrap();
    std::fs::write(
        fixture_state.join("e2e-core-task-recovery-resume-gate"),
        "enabled",
    )
    .unwrap();
    complete_glass_action(
        &mut reopened,
        "glass resume task",
        "Resume task",
        "task resume TASK_ID",
        "task-0001",
    );
    assert!(reopened.wait_for("one-use confirmation required", Duration::from_secs(5)));
    reopened.send(b"y");
    assert!(reopened.wait_for("glass.task.resume", Duration::from_secs(8)));
    let resumed_turn_started = fixture_state.join("e2e-core-task-recovery-resume-started");
    let deadline = Instant::now() + Duration::from_secs(15);
    while !resumed_turn_started.exists() && Instant::now() < deadline {
        reopened.settle(Duration::from_millis(50));
    }
    assert!(
        resumed_turn_started.exists(),
        "explicit task resume did not reach a new Core runtime\n{}",
        reopened.output_tail()
    );
    let resumed_pid_path = fixture_state.join("e2e-core-task-recovery-resumed-pid");
    let resumed_pid = std::fs::read_to_string(&resumed_pid_path).unwrap();
    assert_ne!(resumed_pid.trim(), old_process_id.trim());
    let deadline = Instant::now() + Duration::from_secs(12);
    let resumed_scheduler = loop {
        let scheduler: serde_json::Value =
            serde_json::from_slice(&std::fs::read(&scheduler_path).unwrap()).unwrap();
        let snapshot = &scheduler["tasks"][0]["snapshot"];
        if snapshot["state"] == "running" || Instant::now() >= deadline {
            break scheduler;
        }
        reopened.settle(Duration::from_millis(100));
    };
    let resumed_task = &resumed_scheduler["tasks"][0]["snapshot"];
    assert_eq!(resumed_task["state"], "running");
    assert_eq!(resumed_task["recoveryPending"], false);
    let new_agent_id = resumed_task["assignedAgent"].as_str().unwrap();
    assert_ne!(new_agent_id, old_agent_id);
    let requests_after_task_resume = std::fs::read_to_string(&requests_path).unwrap();
    assert_eq!(prompt_count(&requests_after_task_resume), 2);
    assert!(
        requests_after_task_resume.contains("issue64-task-recovery-prompt"),
        "Core did not receive the explicit task recovery prompt"
    );
    assert!(
        !requests_after_task_resume.contains("queued recovery follow-up"),
        "explicit task resume dispatched the old thread's queue row"
    );
    let after_task_resume_threads: serde_json::Value =
        serde_json::from_slice(&std::fs::read(&thread_registry_path).unwrap()).unwrap();
    assert_eq!(
        after_task_resume_threads["threads"]
            .as_array()
            .unwrap()
            .len(),
        3
    );
    let new_task_thread = after_task_resume_threads["threads"]
        .as_array()
        .unwrap()
        .iter()
        .find(|thread| thread["role"] == "developer" && thread["threadId"] != old_thread_id)
        .unwrap();
    assert_eq!(
        new_task_thread["runs"][0]["coreSessionId"],
        format!("fixture-session-{}", resumed_pid.trim())
    );
    let old_queue_after_resume = after_task_resume_threads["threads"]
        .as_array()
        .unwrap()
        .iter()
        .find(|thread| thread["threadId"] == old_thread_id)
        .unwrap();
    assert_eq!(
        old_queue_after_resume["followUpQueue"][0]["entryId"],
        old_queue_entry_id
    );
    assert_eq!(
        old_queue_after_resume["followUpQueue"][0]["targetRunId"],
        old_run_id
    );
    assert_eq!(old_queue_after_resume["followUpQueue"][0]["state"], "ready");

    std::fs::write(
        fixture_state.join("e2e-core-task-recovery-resume-release"),
        "release",
    )
    .unwrap();
    reopened.kill();
    fixture_child.terminate();
    resumed_fixture_child.terminate();
    let _ = std::fs::remove_file(fake_core);
    let _ = std::fs::remove_dir_all(root);
}

#[test]
fn live_provider_composer_writes_and_verifies_workspace_file() {
    if std::env::var("GLASS_E2E").ok().as_deref() != Some("1")
        || std::env::var("GLASS_LIVE_PROVIDER").ok().as_deref() != Some("1")
    {
        return;
    }
    let browser_smoke = std::env::var("GLASS_LIVE_BROWSER").ok().as_deref() == Some("1");
    let spawn_only = std::env::var("GLASS_LIVE_SPAWN_ONLY").ok().as_deref() == Some("1");

    let core_binary = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../target/debug/glass-core")
        .canonicalize()
        .expect("source-built target/debug/glass-core is available");
    let core_version = Command::new(&core_binary)
        .arg("--version")
        .output()
        .expect("read source-built Core version");
    assert!(
        core_version.status.success(),
        "source-built Core version check failed"
    );
    let core_version = String::from_utf8_lossy(&core_version.stdout)
        .trim()
        .to_owned();

    let root = workspace_root();
    let _project_cleanup = TemporaryProjectGuard(root.clone());
    let fixture_state = root.join(".glass");
    let data_home = root.join(".glass/xdg-data");
    std::fs::create_dir_all(&fixture_state).unwrap();
    let pid_path = fixture_state.join("live-provider-core-pid");
    let trace_path = fixture_state.join("live-provider-core-trace.jsonl");
    let wrapper = fixture_state.join("glass-core-live-wrapper");
    write_live_core_trace_wrapper(&wrapper, &core_binary, &trace_path, &pid_path, None);
    let core_guard = LiveCoreProcessGuard {
        pid_path,
        binary: core_binary.clone(),
    };

    // The existing global XDG_CONFIG_HOME and environment are inherited for
    // provider selection and auth. Only Core's writable data home is isolated.
    let (provider, model) = if browser_smoke {
        (
            "configured provider".to_owned(),
            "configured model".to_owned(),
        )
    } else {
        let probe = Command::new(&core_binary)
            .args(["doctor", "--probe", "--json"])
            .current_dir(&root)
            .env("XDG_DATA_HOME", &data_home)
            .output()
            .expect("run configured Core doctor probe");
        let probe_text = String::from_utf8_lossy(&probe.stdout);
        let probe_json = serde_json::from_str::<serde_json::Value>(&probe_text).unwrap_or_default();
        let diagnostic = format!(
            "{}\n{}\n{}",
            probe_text,
            probe_json["error"].as_str().unwrap_or_default(),
            String::from_utf8_lossy(&probe.stderr)
        );
        let diagnostic_lower = diagnostic.to_ascii_lowercase();
        assert!(
            !diagnostic_lower.contains("429") && !diagnostic_lower.contains("too many requests"),
            "configured Core doctor probe returned HTTP 429; stopping without retry or provider switch"
        );
        assert!(
            probe.status.success() && probe_json["status"] == "ok",
            "configured Core doctor probe failed; details are intentionally suppressed"
        );
        let diagnostic_text = probe_json["text"].as_str().unwrap_or_default();
        let value_for = |prefix: &str| {
            diagnostic_text
                .lines()
                .find_map(|line| line.strip_prefix(prefix))
                .map(str::trim)
                .unwrap_or_default()
                .to_owned()
        };
        let provider = value_for("Connection:")
            .split(" · ")
            .next()
            .unwrap_or_default()
            .to_owned();
        let model = value_for("Model:");
        assert!(
            !provider.is_empty()
                && !model.is_empty()
                && diagnostic_text.contains("Streaming: completed"),
            "configured Core doctor probe did not report provider, model, and completed streaming"
        );
        (provider, model)
    };

    let mut session = Session::start_with_data_home_options(
        &binary(),
        &root,
        100,
        30,
        Some(&wrapper),
        Some(&data_home),
    );
    assert!(session.wait_for("GLASS", Duration::from_secs(8)));
    session.wait_for_agent_surface();

    start_core_conversation(&mut session, "assistant", "live provider smoke");
    assert!(
        session.wait_for_screen("Spawned agent-0002", Duration::from_secs(8)),
        "resident agent did not start before the live prompt; visible status class={}",
        if session
            .visible_output()
            .to_ascii_lowercase()
            .contains("authentication")
        {
            "authentication"
        } else if session
            .visible_output()
            .to_ascii_lowercase()
            .contains("provider")
        {
            "provider"
        } else if session
            .visible_output()
            .to_ascii_lowercase()
            .contains("core unavailable")
        {
            "core-unavailable"
        } else if session
            .visible_output()
            .to_ascii_lowercase()
            .contains("failed")
        {
            "failed"
        } else {
            "unclassified"
        }
    );
    send_ctrl_shift_t(&mut session);
    assert!(session.wait_for("PROJECT THREADS", Duration::from_secs(5)));
    assert!(
        session.wait_for_screen("agent-0002", Duration::from_secs(8)),
        "spawned live-provider thread did not appear in the picker"
    );
    assert!(
        session.wait_for("idle", Duration::from_secs(12)),
        "spawned live-provider agent did not become idle"
    );
    if spawn_only {
        preserve_live_core_trace(&trace_path);
        return;
    }
    session.send(b"\r");
    assert!(session.wait_for_screen("CORE  ", Duration::from_secs(5)));
    session.clear_output();
    session.send(b"\r");
    assert!(
        session.wait_for("▌", Duration::from_secs(5)),
        "composer did not open on the selected resident-agent conversation"
    );

    let prompt = if browser_smoke {
        "Use Glass browser tools to open https://www.amazon.com and read the page title. Start with the native browser. If it returns a specific unsupported-page, resource-limit, or content-operation timeout error, stop that session and explicitly start managed Chromium with no port argument; never attach to an existing browser. Do not sign in, click, submit forms, or change any page state. Do not retry a navigation on the same backend after it has returned an error. Call glass.browser.stop before your final answer. Report whether the page loaded and the exact non-sensitive error if it did not."
    } else {
        "Use the bash tool to create exactly one file named provider-smoke.txt in this project. Its exact content must be `glass live provider smoke` followed by one newline. Then use the bash tool to read the file back and verify its bytes match exactly. Do not change any other files. After verification, respond briefly."
    };
    session.send_slowly(prompt.as_bytes(), Duration::from_millis(2));
    let composer_marker = if browser_smoke {
        "if it did not."
    } else {
        "respond briefly."
    };
    assert!(session.wait_for_composer_text(composer_marker, Duration::from_secs(5)));
    session.send(b"\r");

    let file_path = root.join("provider-smoke.txt");
    let expected = b"glass live provider smoke\n";
    let registry_path = fixture_state.join("threads/registry.json");
    let mut completed = false;
    let mut observed_429 = false;
    let mut run_classification = "missing".to_owned();
    let mut send_status = "missing".to_owned();
    let mut engine_request_id_present = false;
    let mut failed_status_observed_at = None;
    let mut projected_failure_class = "unobserved";
    // Core's default provider request deadline is 600 seconds. Stop only
    // after that bounded request timeout can produce its correlated runtime
    // response; the former 90-second cutoff killed a still-running child and
    // could not distinguish a slow provider stream from a missing reply.
    let timeout_secs = std::env::var("GLASS_LIVE_PROVIDER_TIMEOUT_SECS")
        .ok()
        .and_then(|value| value.parse::<u64>().ok())
        .filter(|value| (15..=610).contains(value))
        .unwrap_or(610);
    let deadline = Instant::now() + Duration::from_secs(timeout_secs);
    while Instant::now() < deadline {
        session.settle(Duration::from_millis(200));
        let terminal_output = session.output().to_ascii_lowercase();
        let visible_output = session.visible_output().to_ascii_lowercase();
        let normalized_visible_output = visible_output
            .split_whitespace()
            .collect::<Vec<_>>()
            .join(" ");
        for class in [
            "authentication",
            "provider",
            "protocol",
            "invalid_input",
            "busy",
            "limit",
            "operation",
            "unsupported_method",
            "request",
        ] {
            if normalized_visible_output.contains(&format!("failed: {class}")) {
                projected_failure_class = class;
                break;
            }
        }
        observed_429 = terminal_output.contains("429")
            || terminal_output.contains("too many requests")
            || terminal_output.contains("rate limit exceeded");
        if observed_429 {
            break;
        }

        let registry = std::fs::read(&registry_path)
            .ok()
            .and_then(|bytes| serde_json::from_slice::<serde_json::Value>(&bytes).ok());
        if let Some(threads) = registry
            .as_ref()
            .and_then(|value| value["threads"].as_array())
            && let Some((classification, status, request_id_present)) =
                threads.iter().rev().find_map(|thread| {
                    let attempt = thread["sendAttempts"].as_array()?.last()?;
                    let target_run_id = attempt["targetRunId"].as_str()?;
                    let run = thread["runs"]
                        .as_array()?
                        .iter()
                        .find(|run| run["runId"].as_str() == Some(target_run_id))?;
                    Some((
                        run["classification"].as_str()?.to_owned(),
                        attempt["status"].as_str()?.to_owned(),
                        attempt["engineRequestId"].as_str().is_some(),
                    ))
                })
        {
            run_classification = classification;
            send_status = status;
            engine_request_id_present = request_id_present;
        }

        if send_status == "failed" {
            let failed_at = failed_status_observed_at.get_or_insert_with(Instant::now);
            if (run_classification != "working"
                && projected_failure_class != "unobserved"
                && failed_at.elapsed() >= Duration::from_millis(1200))
                || failed_at.elapsed() >= Duration::from_secs(5)
            {
                break;
            }
        } else {
            failed_status_observed_at = None;
        }

        if browser_smoke && run_classification == "idle" && send_status == "settled" {
            completed = true;
            break;
        }
        if !browser_smoke
            && run_classification == "idle"
            && send_status == "settled"
            && std::fs::read(&file_path).is_ok_and(|content| content == expected)
        {
            completed = true;
            break;
        }
    }
    let file_content = std::fs::read(&file_path).ok();
    let file_exists = file_content.is_some();
    let file_length = file_content.as_ref().map_or(0, Vec::len);
    let trace = std::fs::read_to_string(&trace_path).unwrap_or_default();
    let trace_records = trace
        .lines()
        .filter_map(|line| serde_json::from_str::<serde_json::Value>(line).ok())
        .collect::<Vec<_>>();
    let prompt_elapsed_ms = trace_records
        .iter()
        .find(|record| record["direction"] == "request" && record["method"] == "turn/prompt")
        .and_then(|record| record["elapsed_ms"].as_u64());
    let first_text_elapsed_ms = trace_records
        .iter()
        .filter(|record| record["direction"] == "response" && record["event_type"] == "text")
        .filter_map(|record| record["elapsed_ms"].as_u64())
        .min();
    let settled_elapsed_ms = trace_records
        .iter()
        .filter(|record| record["direction"] == "response" && record["event_type"] == "settled")
        .filter_map(|record| record["elapsed_ms"].as_u64())
        .max();
    let request_to_first_text_ms = prompt_elapsed_ms
        .zip(first_text_elapsed_ms)
        .map(|(start, first)| first.saturating_sub(start));
    let request_to_settled_ms = prompt_elapsed_ms
        .zip(settled_elapsed_ms)
        .map(|(start, settled)| settled.saturating_sub(start));
    let request_id_digest = std::fs::read(&registry_path)
        .ok()
        .and_then(|bytes| serde_json::from_slice::<serde_json::Value>(&bytes).ok())
        .and_then(|registry| {
            registry["threads"]
                .as_array()?
                .iter()
                .rev()
                .find_map(|thread| {
                    let attempt = thread["sendAttempts"].as_array()?.last()?;
                    let request_id = attempt["engineRequestId"].as_str()?;
                    Some(format!("{:x}", sha2::Sha256::digest(request_id.as_bytes())))
                })
        });
    let prompt_request_digests = trace_records
        .iter()
        .filter(|record| record["direction"] == "request" && record["method"] == "turn/prompt")
        .filter_map(|record| record["id_sha256"].as_str())
        .collect::<Vec<_>>();
    let attempt_matches_prompt = request_id_digest
        .as_deref()
        .is_some_and(|digest| prompt_request_digests.contains(&digest));
    let matching_response = request_id_digest.as_deref().is_some_and(|digest| {
        trace_records
            .iter()
            .any(|record| record["direction"] == "response" && record["id_sha256"] == digest)
    });
    let correlated_response_position = request_id_digest.as_deref().and_then(|digest| {
        trace_records
            .iter()
            .position(|record| record["direction"] == "response" && record["id_sha256"] == digest)
    });
    let settled_position = trace_records
        .iter()
        .rposition(|record| record["event_type"] == "settled");
    let settled_precedes_correlated_response = settled_position
        .zip(correlated_response_position)
        .is_some_and(|(settled, response)| settled < response);
    let safe_error_frames = trace_records
        .iter()
        .filter(|record| record["direction"] == "response" && record.get("error_code").is_some())
        .map(|record| {
            format!(
                "code={:?},kind={},retryable={}",
                record["error_code"].as_i64(),
                record["error_kind"].as_str().unwrap_or("unknown"),
                record["retryable"]
                    .as_bool()
                    .map_or("unknown", |value| if value { "true" } else { "false" })
            )
        })
        .collect::<Vec<_>>();
    let ordered_trace = trace_records
        .iter()
        .map(|record| {
            format!(
                "pid{}:{}ms:{}:{}:tool={}:{}:{}",
                record["process_id"].as_u64().unwrap_or_default(),
                record["elapsed_ms"].as_u64().unwrap_or_default(),
                record["direction"].as_str().unwrap_or("unknown"),
                record["method"]
                    .as_str()
                    .or_else(|| record["event_type"].as_str())
                    .unwrap_or("frame"),
                record["tool_name"].as_str().unwrap_or("-"),
                record["tool_error"]
                    .as_bool()
                    .map_or("-", |value| if value { "error" } else { "ok" }),
                record["error_kind"].as_str().unwrap_or("-")
            )
        })
        .collect::<Vec<_>>();
    let trace_summary = format!(
        "prompt_request_count={}, request_to_first_text_ms={request_to_first_text_ms:?}, request_to_settled_ms={request_to_settled_ms:?}, attempt_matches_prompt={}, correlated_response={}, safe_error_frames={:?}, ordered_frames={:?}",
        prompt_request_digests.len(),
        attempt_matches_prompt,
        matching_response,
        safe_error_frames,
        ordered_trace
    );
    if browser_smoke {
        session.send(b"q");
        let _ = session.wait_for("QUIT", Duration::from_secs(3));
        session.send(b"\r");
        if !session.wait_for_exit(Duration::from_secs(5)) {
            session.kill();
        }
    }
    preserve_live_core_trace(&trace_path);
    assert!(
        completed,
        "live provider verification incomplete: file_exists={file_exists}, file_length={file_length}, run_classification={run_classification}, send_status={send_status}, engine_request_id_present={engine_request_id_present}, projected_failure_class={projected_failure_class}, observed_429={observed_429}, trace=({trace_summary}); no retry was attempted"
    );
    assert!(
        attempt_matches_prompt,
        "stored send attempt does not match the prompt request ID: {trace_summary}"
    );
    assert!(
        matching_response,
        "no JSON-RPC response matches the prompt attempt ID: {trace_summary}"
    );
    assert!(
        settled_precedes_correlated_response,
        "Core did not settle the turn before its matching response: {trace_summary}"
    );
    if !browser_smoke {
        assert_eq!(std::fs::read(&file_path).unwrap(), expected);
    }
    assert!(
        session.wait_for("GLASS AGENT", Duration::from_secs(5)),
        "settled assistant message was not rendered in the shared transcript"
    );
    let transcript = session.visible_output();
    let rendered_roles = ["YOU", "GLASS AGENT", "SYSTEM", "ERROR"]
        .into_iter()
        .filter(|role| transcript.contains(role))
        .collect::<Vec<_>>();
    assert!(
        transcript.contains("GLASS AGENT"),
        "live Core turn did not render its assistant role in the current transcript frame; observed role labels: {rendered_roles:?}"
    );
    assert!(
        transcript.contains("YOU"),
        "live composer prompt did not render with the human role in the current transcript frame; observed role labels: {rendered_roles:?}"
    );
    assert!(
        !transcript.contains("Agent playbook: inspect, write session todos"),
        "internal Glass playbook appeared in the live transcript"
    );

    if browser_smoke {
        assert!(
            transcript.contains("glass.browser.navigate"),
            "the configured Core provider did not route a navigation through Glass browser tools"
        );
        assert!(
            !transcript.contains("Tool repair exhausted"),
            "browser outcome was followed by invalid tool-call exhaustion; inspect the visible schema-path diagnostic"
        );
    }

    if !browser_smoke {
        session.kill();
    }
    core_guard.terminate();
    println!(
        "live provider composer smoke passed: provider={provider}; model={model}; Core={core_version}; request_to_first_text_ms={request_to_first_text_ms:?}; request_to_settled_ms={request_to_settled_ms:?}; file content and shared transcript roles verified"
    );
}

#[test]
fn gc_commands_are_discoverable_and_forwarded_from_the_launcher_terminal() {
    if std::env::var("GLASS_E2E").ok().as_deref() != Some("1") {
        return;
    }
    let root = workspace_root();
    let fake_core = fake_core_binary(&root);
    std::fs::create_dir_all(root.join(".glass")).unwrap();
    std::fs::write(root.join(".glass/e2e-core-request-log"), "enabled").unwrap();
    let mut session = Session::start_with_core_binary(&binary(), &root, 100, 30, Some(&fake_core));
    session.wait_for_agent_surface();

    // `/` discovers the current Core catalogue without a greeting turn.
    session.send(b"/");
    assert!(
        session.wait_for("/status", Duration::from_secs(8)),
        "Core command catalogue was not discoverable at fresh launch\n{}",
        session.output_tail()
    );
    assert!(session.visible_output().contains("/model"));
    session.send(b"status\r");
    assert!(
        session.wait_for("fixture-model", Duration::from_secs(8)),
        "slash-selected /status was not forwarded to the Core runtime\n{}",
        session.output_tail()
    );
    session.send(b"\x1b[27u");
    session.send(b"/");
    assert!(session.wait_for("/model", Duration::from_secs(5)));
    session.send(b"model");
    assert!(session.wait_for("Select Core model", Duration::from_secs(5)));
    session.send(b"\r");
    assert!(
        session.wait_for("claude-opus-4", Duration::from_secs(20)),
        "/model should open its in-Glass provider model picker\n{}",
        session.output_tail()
    );
    session.send(b"\r");
    assert!(
        session.wait_for(
            "Asking Glass Core to use anthropic/claude-opus-4",
            Duration::from_secs(5)
        ),
        "selected model was not routed to the current Core session\n{}",
        session.output_tail()
    );
    assert!(
        !session
            .visible_output()
            .contains("FAKE GLASS CORE NATIVE UI"),
        "normal slash selection must not launch the standalone Core TUI"
    );
    let requests = root.join(".glass/e2e-core-requests.jsonl");
    let deadline = std::time::Instant::now() + Duration::from_secs(8);
    let mut request_log = String::new();
    while std::time::Instant::now() < deadline {
        request_log = std::fs::read_to_string(&requests).unwrap_or_default();
        if request_log.contains("session/configure") {
            break;
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    assert!(
        request_log.contains("session/configure"),
        "model choice did not reach Core\n{request_log}\n{}",
        session.output_tail()
    );
    assert!(
        request_log.contains("claude-opus-4"),
        "wrong Core model selected\n{request_log}"
    );

    session.kill();
    let _ = std::fs::remove_file(fake_core);
    let _ = std::fs::remove_dir_all(root);
}

#[test]
fn gc_palette_commands_use_owned_surfaces_and_return_to_the_composer_in_pty() {
    if std::env::var("GLASS_E2E").ok().as_deref() != Some("1") {
        return;
    }
    for (width, height) in [(58, 24), (80, 24), (120, 36)] {
        let root = workspace_root();
        let _root_guard = TemporaryProjectGuard(root.clone());
        let launcher_dir = root.join("launcher");
        std::fs::create_dir_all(&launcher_dir).unwrap();
        let launcher = launcher_dir.join("glass");
        std::fs::hard_link(std::path::Path::new(&binary()), &launcher)
            .expect("link the exact launcher under test");
        let fake_core = fake_core_binary_with_mode("mixed");
        let adjacent_core = launcher_dir.join("glass-core");
        std::fs::copy(&fake_core, &adjacent_core).expect("install adjacent fake Core fixture");
        let mut permissions = std::fs::metadata(&adjacent_core).unwrap().permissions();
        permissions.set_mode(0o755);
        std::fs::set_permissions(&adjacent_core, permissions).unwrap();
        let data_home = root.join("data-home");
        let fixture_state = root.join(".glass");
        std::fs::create_dir_all(&fixture_state).unwrap();
        std::fs::write(fixture_state.join("e2e-core-request-log"), "enabled").unwrap();
        let mut core_guard =
            FixtureChildGuard::new(root.join(".glass/agent-sessions/fixture-runtime-pid"));
        let mut session = Session::start_with_data_home_options(
            &launcher.display().to_string(),
            &root,
            width,
            height,
            None,
            Some(&data_home),
        );
        session.wait_for_agent_surface();

        let palette_start = session.output().len();
        session.send(b"/");
        assert!(
            session.wait_for_output_after(palette_start, "/compact", Duration::from_secs(8)),
            "Core command catalogue was not ready at {width}x{height}\n{}",
            session.output_tail()
        );
        session.send(b"help");
        let request_start = session.output().len();
        session.send(b"\r");
        let received_help = session.wait_for_output_after(
            request_start,
            "HELP_PANEL_MARKER",
            Duration::from_secs(8),
        );
        assert!(
            received_help,
            "Core help panel did not receive its result at {width}x{height}\n{}\nfixture requests: {}",
            session.output_tail(),
            std::fs::read_to_string(fixture_state.join("e2e-core-requests.jsonl"))
                .unwrap_or_default()
        );
        let help = session.terminal.screen().contents();
        assert!(
            help.contains("/status"),
            "loaded Core help content missing at {width}x{height}: {help}"
        );
        capture_pty_frame("help", width, height, &session.buffer);

        let close_start = session.output().len();
        session.send(b"\x1b[27u");
        session.send(b"/");
        session.send(b"status");
        session.send(b"\r");
        let received_status =
            session.wait_for_output_after(close_start, "fixture-session", Duration::from_secs(8));
        capture_pty_frame("status-result", width, height, &session.buffer);
        assert!(
            received_status,
            "status result did not use its own panel at {width}x{height}\n{}",
            session.output_tail()
        );
        assert!(
            session
                .visible_output_from(close_start)
                .contains("fixture-session"),
            "status panel omitted its typed payload"
        );
        capture_pty_frame("status", width, height, &session.buffer);

        let model_start = session.output().len();
        session.send(b"\x1b[27u");
        session.send(b"/");
        session.send(b"model");
        session.send(b"\r");
        assert!(
            session.wait_for_output_after(model_start, "claude-opus-4", Duration::from_secs(8)),
            "model command did not open the provider picker at {width}x{height}\n{}",
            session.output_tail()
        );
        capture_pty_frame("model", width, height, &session.buffer);
        // The first Escape returns from the model picker to the Core palette;
        // the second closes the palette and preserves its query as a draft.
        session.send(b"\x1b[27u");
        session.send(b"\x1b[27u");
        session.send(b"\x7f\x7f\x7f\x7f\x7f\x7f");

        let settings_start = session.output().len();
        session.send(b"/");
        assert!(
            session.wait_for_output_after(settings_start, "/compact", Duration::from_secs(8)),
            "Core command palette did not reopen before /settings at {width}x{height}\n{}",
            session.output_tail()
        );
        session.send(b"settings");
        session.send(b"\r");
        let received_settings = session.wait_for_output_after(
            settings_start,
            "provider anthropic · model",
            Duration::from_secs(8),
        );
        capture_pty_frame("settings-result", width, height, &session.buffer);
        assert!(
            received_settings,
            "Core /settings did not open the provider settings panel at {width}x{height}\n{}",
            session.output_tail()
        );
        let settings_frame = session.terminal.screen().contents();
        assert!(settings_frame.contains("claude-opus-4"), "{settings_frame}");
        assert!(
            settings_frame.contains("Choose a model below"),
            "Core settings details were not presented at {width}x{height}\n{settings_frame}"
        );
        assert!(
            session.wait_for_output_after(
                settings_start,
                "tool mode: mixed",
                Duration::from_secs(8)
            ),
            "Core session details did not arrive through the settings RPC at {width}x{height}\n{}",
            session.output_tail()
        );
        let settings_frame = session.terminal.screen().contents();
        assert!(
            !settings_frame.contains("must-not-be-copied"),
            "private session metadata leaked into the settings panel"
        );
        capture_pty_frame("settings", width, height, &session.buffer);

        session.send(b"\x1b[27u");
        session.send(b"\x1b[27u");
        session.send(b"\x7f\x7f\x7f\x7f\x7f\x7f\x7f\x7f\x7f");
        for command in ["history", "todo"] {
            let unsupported_start = session.output().len();
            session.send(b"\x1b[27u");
            session.send(b"/");
            session.send(command.as_bytes());
            session.send(b"\r");
            assert!(
                session.wait_for_output_after(
                    unsupported_start,
                    &format!("CORE · /{command}"),
                    Duration::from_secs(5)
                ),
                "unsupported /{command} did not use an owner panel at {width}x{height}\n{}",
                session.output_tail()
            );
            let unsupported = session
                .terminal
                .screen()
                .contents()
                .split_whitespace()
                .collect::<Vec<_>>()
                .join(" ");
            assert!(
                unsupported.contains("Not available in this Glass workspace"),
                "unsupported /{command} lost its explanation: {unsupported}"
            );
            assert!(unsupported.contains("No action was run"));
            capture_pty_frame(
                &format!("unsupported-{command}"),
                width,
                height,
                &session.buffer,
            );
        }

        let error_start = session.output().len();
        session.send(b"\x1b[27u");
        session.send(b"/");
        session.send(b"error");
        session.send(b"\r");
        let received_error = session.wait_for_output_after(
            error_start,
            "Glass Core /error failed",
            Duration::from_secs(8),
        );
        capture_pty_frame("error-result", width, height, &session.buffer);
        assert!(
            received_error,
            "command error did not stay in its panel at {width}x{height}\n{}",
            session.output_tail()
        );
        let error_panel = session.terminal.screen().contents();
        let runtime_requests =
            std::fs::read_to_string(fixture_state.join("e2e-core-requests.jsonl"))
                .unwrap_or_default()
                .lines()
                .filter_map(|line| serde_json::from_str::<serde_json::Value>(line).ok())
                .map(|request| {
                    serde_json::json!({
                        "method": request.get("method"),
                        "command": request.pointer("/params/name"),
                    })
                })
                .collect::<Vec<_>>();
        assert!(
            error_panel.contains("failed"),
            "error panel lost its title/status: {error_panel}\nCore requests: {runtime_requests:?}"
        );
        capture_pty_frame("error", width, height, &session.buffer);

        session.send(b"\x1b[27u");
        session.send(b"x");
        assert!(
            session.wait_for_composer_text("x", Duration::from_secs(4)),
            "Esc did not return focus to the always-ready composer at {width}x{height}\n{}",
            session.output_tail()
        );
        let composer_frame = session.terminal.screen().contents();
        assert!(
            !composer_frame.contains("Waiting for Glass Core /error"),
            "closed command panel resumed a pending state at {width}x{height}"
        );
        for panel_content in [
            "HELP_PANEL_MARKER",
            "fixture command failed",
            "No action was run",
        ] {
            assert!(
                !composer_frame.contains(panel_content),
                "closed command content `{panel_content}` leaked into the composer frame at {width}x{height}\n{composer_frame}"
            );
        }

        let request_records =
            std::fs::read_to_string(fixture_state.join("e2e-core-requests.jsonl"))
                .unwrap_or_default()
                .lines()
                .filter_map(|line| serde_json::from_str::<serde_json::Value>(line).ok())
                .collect::<Vec<_>>();
        let executed_commands = request_records
            .iter()
            .filter(|request| request["method"] == "commands/execute")
            .filter_map(|request| {
                request
                    .pointer("/params/name")
                    .and_then(|name| name.as_str())
            })
            .collect::<Vec<_>>();
        assert_eq!(executed_commands, ["help", "status", "error"]);
        assert!(
            request_records
                .iter()
                .all(|request| request["method"] != "turn/prompt"),
            "palette commands or unsupported routes created an agent turn"
        );
        capture_pty_frame("composer", width, height, &session.buffer);

        session.kill();
        core_guard.terminate();
        let _ = std::fs::remove_file(fake_core);
    }
}

#[test]
fn gc_slash_palette_scroll_and_dismissal_stay_out_of_chat() {
    if std::env::var("GLASS_E2E").ok().as_deref() != Some("1") {
        return;
    }
    for (width, height) in [(58, 24), (120, 36)] {
        let root = workspace_root();
        let fixture_state = root.join(".glass");
        std::fs::create_dir_all(&fixture_state).unwrap();
        std::fs::write(fixture_state.join("e2e-core-request-log"), "enabled").unwrap();
        let fake_core = fake_core_binary_with_mode("many-commands");
        let mut session =
            Session::start_with_core_binary(&binary(), &root, width, height, Some(&fake_core));
        session.wait_for_agent_surface();

        // Fresh launch '/' initializes the idle GC session and discovers its
        // dynamic catalogue without a provider turn. Typing a Core-specific
        // query filters the complete catalogue, including non-primary rows.
        session.send(b"/");
        session.send(b"command-");
        assert!(
            session.wait_for_screen("/command-00", Duration::from_secs(8)),
            "catalogue did not load at {width}x{height}\n{}",
            session.output_tail()
        );
        let requests_path = fixture_state.join("e2e-core-requests.jsonl");
        let request_count = || {
            std::fs::read_to_string(&requests_path)
                .unwrap_or_default()
                .lines()
                .filter(|line| line.contains("\"method\":\"commands/list\""))
                .count()
        };
        session.clear_output();
        session.send(&[0x7f; 9]);
        assert!(
            session.wait_for("Command menu closed", Duration::from_secs(5)),
            "Backspace did not close the empty slash menu at {width}x{height}\n{}",
            session.output_tail()
        );
        let closed_frame = session.visible_output();
        assert!(
            !closed_frame.contains("/command-00") && !closed_frame.contains("/command-23"),
            "palette discovery leaked into the transcript at {width}x{height}\n{closed_frame}"
        );

        session.clear_output();
        session.send(b"/");
        session.send(b"command");
        assert!(
            session.wait_for_screen("/command-00", Duration::from_secs(5)),
            "cached catalogue did not reopen at {width}x{height}\n{}",
            session.output_tail()
        );
        assert_eq!(request_count(), 1, "reopening duplicated commands/list");
        assert!(
            session.wait_for("/command-00", Duration::from_secs(5)),
            "search did not expose the full Core catalogue at {width}x{height}\n{}",
            session.output_tail()
        );
        assert_eq!(
            request_count(),
            1,
            "opening and reopening the palette should issue one catalogue request"
        );

        // Move eight rows on a compact phone-like terminal. Render tests also
        // inspect the selected screen cell and pointer-row mapping.
        session.clear_output();
        let mut down_keys = Vec::new();
        for _ in 0..8 {
            down_keys.extend_from_slice(b"\x1b[B");
        }
        session.send(&down_keys);
        assert!(
            session.wait_for_output_after(0, "/command-08", Duration::from_secs(5)),
            "selection/viewport diverged at {width}x{height}\n{}",
            session.output_tail()
        );
        session.clear_output();
        session.send(b"\x1b[H");
        assert!(
            session.wait_for_output_after(0, "/command-00", Duration::from_secs(5)),
            "Home did not select the first visible command at {width}x{height}\n{}",
            session.output_tail()
        );
        session.clear_output();
        session.send(b"\x1b[F");
        assert!(
            session.wait_for_output_after(0, "Start debug session", Duration::from_secs(5)),
            "End did not select the final filtered Glass action at {width}x{height}\n{}",
            session.output_tail()
        );

        // Escape restores the query as an unsent composer draft.
        session.clear_output();
        session.send(b"-08");
        assert!(
            session.wait_for("/command-08", Duration::from_secs(5)),
            "query did not narrow to the selected Core command at {width}x{height}\n{}",
            session.output_tail()
        );
        session.clear_output();
        session.send(b"\x1b");
        assert!(
            session.wait_for_output_after(0, "/command-08", Duration::from_secs(5)),
            "Escape did not restore the slash query at {width}x{height}\n{}",
            session.output_tail()
        );
        let closed_with_draft = session.visible_output();
        assert!(!closed_with_draft.contains("YOU  /command-08"));
        assert!(!closed_with_draft.contains("/command-00"));

        session.kill();
        let _ = std::fs::remove_file(fake_core);
        let _ = std::fs::remove_dir_all(root);
    }
}

#[test]
fn live_core_greeting_settles_without_glass_approval_notice() {
    if std::env::var("GLASS_E2E").ok().as_deref() != Some("1")
        || std::env::var("GLASS_LIVE_GREETING").ok().as_deref() != Some("1")
    {
        return;
    }
    let root = workspace_root();
    let _cleanup = TemporaryProjectGuard(root.clone());
    let core_binary = std::env::var_os("GLASS_LIVE_CORE_BINARY")
        .map(std::path::PathBuf::from)
        .unwrap_or_else(|| {
            std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../target/debug/glass-core")
        });
    assert!(core_binary.is_file(), "Glass Core binary is missing");

    let fixture_state = root.join(".glass");
    std::fs::create_dir_all(&fixture_state).unwrap();
    let wrapper = root.join("core-wrapper");
    let trace_path = fixture_state.join("core-trace.jsonl");
    let pid_path = fixture_state.join("core.pid");
    let diagnostic_path = fixture_state.join("runtime-trace");
    write_live_core_trace_wrapper(
        &wrapper,
        &core_binary,
        &trace_path,
        &pid_path,
        Some(&diagnostic_path),
    );
    let core_guard = LiveCoreProcessGuard {
        pid_path,
        binary: core_binary,
    };
    let mut session = Session::start_with_core_binary(&binary(), &root, 118, 32, Some(&wrapper));
    assert!(session.wait_for("GLASS", Duration::from_secs(8)));
    assert!(
        session.wait_for_screen("CORE  Idle", Duration::from_secs(15)),
        "real launcher did not report Core availability\n{}",
        session.visible_output()
    );

    assert!(session.wait_for("▌", Duration::from_secs(5)));
    session.send_slowly(b"hello", Duration::from_millis(30));
    assert!(session.wait_for_composer_text("hello", Duration::from_secs(5)));
    session.send(b"\r");

    let registry_path = root.join(".glass/threads/registry.json");
    let deadline = Instant::now() + Duration::from_secs(120);
    let settled = loop {
        session.settle(Duration::from_millis(100));
        let settled = std::fs::read(&registry_path)
            .ok()
            .and_then(|bytes| serde_json::from_slice::<serde_json::Value>(&bytes).ok())
            .and_then(|registry| {
                registry
                    .get("threads")
                    .and_then(serde_json::Value::as_array)
                    .map(|threads| {
                        threads.iter().any(|thread| {
                            let Some(runs) =
                                thread.get("runs").and_then(serde_json::Value::as_array)
                            else {
                                return false;
                            };
                            let Some(latest_run) = runs.last() else {
                                return false;
                            };
                            let Some(run_id) =
                                latest_run.get("runId").and_then(serde_json::Value::as_str)
                            else {
                                return false;
                            };
                            latest_run
                                .get("classification")
                                .and_then(serde_json::Value::as_str)
                                == Some("idle")
                                && thread
                                    .get("sendAttempts")
                                    .and_then(serde_json::Value::as_array)
                                    .is_some_and(|attempts| {
                                        attempts.iter().any(|attempt| {
                                            attempt
                                                .get("targetRunId")
                                                .and_then(serde_json::Value::as_str)
                                                == Some(run_id)
                                                && attempt
                                                    .get("status")
                                                    .and_then(serde_json::Value::as_str)
                                                    == Some("settled")
                                        })
                                    })
                        })
                    })
            })
            .unwrap_or(false);
        if settled {
            break true;
        }
        if session.child.try_wait().ok().flatten().is_some() || Instant::now() >= deadline {
            break false;
        }
    };
    preserve_live_core_trace(&trace_path);
    let registry_summary = std::fs::read(&registry_path)
        .ok()
        .and_then(|bytes| serde_json::from_slice::<serde_json::Value>(&bytes).ok())
        .map(|registry| {
            let threads = registry
                .get("threads")
                .and_then(serde_json::Value::as_array)
                .into_iter()
                .flatten()
                .map(|thread| {
                    let runs = thread
                        .get("runs")
                        .and_then(serde_json::Value::as_array)
                        .into_iter()
                        .flatten()
                        .map(|run| {
                            serde_json::json!({
                                "classification": run.get("classification"),
                                "engine": run.get("engine"),
                            })
                        })
                        .collect::<Vec<_>>();
                    let attempts = thread
                        .get("sendAttempts")
                        .and_then(serde_json::Value::as_array)
                        .into_iter()
                        .flatten()
                        .map(|attempt| {
                            serde_json::json!({
                                "mode": attempt.get("mode"),
                                "status": attempt.get("status"),
                                "targetRunId": attempt.get("targetRunId"),
                            })
                        })
                        .collect::<Vec<_>>();
                    serde_json::json!({"runs": runs, "sendAttempts": attempts})
                })
                .collect::<Vec<_>>();
            serde_json::json!({"threads": threads})
        })
        .unwrap_or_else(|| serde_json::json!({"unavailable": true}));
    let core_runtime_phases = runtime_phase_summary(&root);
    preserve_runtime_phase_traces(&root);
    assert!(
        settled,
        "real Core greeting did not reach an idle run and settled send; safe registry summary: {registry_summary}; Core phase trace: {core_runtime_phases}"
    );

    session.settle(Duration::from_millis(300));
    let final_frame = session.visible_output();
    assert!(
        final_frame.contains("idle"),
        "settled selected session did not report its idle lifecycle\n{final_frame}"
    );
    assert!(
        !final_frame
            .to_ascii_lowercase()
            .contains("waiting for approval"),
        "Glass displayed an approval notice after a Core greeting settled"
    );
    assert!(
        !final_frame.contains("AGENT approval"),
        "Glass retained a second agent approval indicator"
    );
    session.kill();
    core_guard.terminate();
}

#[test]
fn live_core_browser_task_uses_native_glass_host_integration_on_local_fixture() {
    if std::env::var("GLASS_E2E").ok().as_deref() != Some("1")
        || std::env::var("GLASS_LIVE_BROWSER").ok().as_deref() != Some("1")
    {
        return;
    }

    let root = workspace_root();
    let _cleanup = TemporaryProjectGuard(root.clone());
    let fixture = LocalHttpFixture::start();
    let core_binary = std::env::var_os("GLASS_LIVE_CORE_BINARY")
        .map(std::path::PathBuf::from)
        .unwrap_or_else(|| {
            std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../target/debug/glass-core")
        });
    assert!(core_binary.is_file(), "Glass Core binary is missing");

    let fixture_state = root.join(".glass");
    let data_home = fixture_state.join("xdg-data");
    std::fs::create_dir_all(&fixture_state).unwrap();
    let wrapper = fixture_state.join("core-wrapper");
    let trace_path = fixture_state.join("core-trace.jsonl");
    let pid_path = fixture_state.join("core.pid");
    write_live_core_trace_wrapper(&wrapper, &core_binary, &trace_path, &pid_path, None);
    let core_guard = LiveCoreProcessGuard {
        pid_path,
        binary: core_binary,
    };
    let mut session = Session::start_with_data_home_options(
        &binary(),
        &root,
        118,
        32,
        Some(&wrapper),
        Some(&data_home),
    );
    assert!(session.wait_for("GLASS", Duration::from_secs(8)));
    assert!(
        session.wait_for_screen("CORE  Idle", Duration::from_secs(20)),
        "configured Core did not become available; no provider retry was attempted"
    );

    assert!(session.wait_for("▌", Duration::from_secs(5)));
    let prompt = format!(
        "Use only advertised Glass browser tools, not bash. Start native. Navigate once to {}/oversized and record the CSS resource-limit error. Then navigate the same session to {}, observe, click Open fixture link using its current semantic reference and revision through glass.browser.act, and observe again. Do not retry the oversized URL. Stop. Report backend, recovery result, title, and clicked marker. marker clicked 91af",
        fixture.url.trim_end_matches("/fixture.html"),
        fixture.url
    );
    session.send_slowly(prompt.as_bytes(), Duration::from_millis(8));
    assert!(
        session.wait_for_composer_text("marker clicked 91af", Duration::from_secs(10)),
        "browser task prompt was not visible in the composer; did not send it to Core"
    );
    session.send(b"\r");

    let registry_path = fixture_state.join("threads/registry.json");
    let deadline = Instant::now() + Duration::from_secs(180);
    let mut settled = false;
    while Instant::now() < deadline {
        session.settle(Duration::from_millis(200));
        settled = std::fs::read(&registry_path)
            .ok()
            .and_then(|bytes| serde_json::from_slice::<serde_json::Value>(&bytes).ok())
            .and_then(|registry| {
                registry
                    .get("threads")
                    .and_then(serde_json::Value::as_array)
                    .map(|threads| {
                        threads.iter().any(|thread| {
                            let Some(run) = thread
                                .get("runs")
                                .and_then(serde_json::Value::as_array)
                                .and_then(|runs| runs.last())
                            else {
                                return false;
                            };
                            let Some(run_id) = run.get("runId").and_then(serde_json::Value::as_str)
                            else {
                                return false;
                            };
                            run.get("classification")
                                .and_then(serde_json::Value::as_str)
                                == Some("idle")
                                && thread
                                    .get("sendAttempts")
                                    .and_then(serde_json::Value::as_array)
                                    .is_some_and(|attempts| {
                                        attempts.iter().any(|attempt| {
                                            attempt
                                                .get("targetRunId")
                                                .and_then(serde_json::Value::as_str)
                                                == Some(run_id)
                                                && attempt
                                                    .get("status")
                                                    .and_then(serde_json::Value::as_str)
                                                    == Some("settled")
                                        })
                                    })
                        })
                    })
            })
            .unwrap_or(false);
        if settled {
            break;
        }
        if session.child.try_wait().ok().flatten().is_some() {
            break;
        }
    }

    let normalized = session
        .visible_output()
        .to_ascii_lowercase()
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ");
    let safe_trace = std::fs::read_to_string(&trace_path)
        .unwrap_or_default()
        .lines()
        .filter_map(|line| serde_json::from_str::<serde_json::Value>(line).ok())
        .map(|record| {
            format!(
                "{}:{}:{}:{}",
                record["event_type"].as_str().unwrap_or("frame"),
                record["tool_name"].as_str().unwrap_or("-"),
                record["tool_error"]
                    .as_bool()
                    .map_or("-", |value| if value { "error" } else { "ok" }),
                record["error_kind"].as_str().unwrap_or("-")
            )
        })
        .collect::<Vec<_>>()
        .join(", ");
    let browser_action_settled = safe_trace.contains("tool_end:glass.browser.act:ok");
    let oversized_navigation_failed = safe_trace.contains("tool_end:glass.browser.navigate:error");
    preserve_live_core_trace(&trace_path);
    session.kill();
    assert!(
        settled,
        "configured Core browser task did not settle; no automatic retry was attempted; sanitized trace: {safe_trace}"
    );
    assert!(
        normalized.contains("glass.browser.start")
            && normalized.contains("glass.browser.navigate")
            && normalized.contains("glass.browser.observe")
            && normalized.contains("glass.browser.act"),
        "transcript did not show the native Glass browser tool flow"
    );
    assert!(
        normalized.contains("native")
            && normalized.contains("glass native fixture")
            && normalized.contains("native-fixture-7e41"),
        "Core did not report the expected local page/backend result"
    );
    assert!(
        normalized.contains("native-clicked-91af"),
        "Core did not verify the result of a Glass browser action"
    );
    assert!(
        browser_action_settled && oversized_navigation_failed,
        "Core did not execute both the oversized-page failure and native browser action; sanitized trace: {safe_trace}"
    );

    core_guard.terminate();
    drop(fixture);
}

#[test]
fn fake_core_browser_flow_uses_real_host_router_for_recovery_and_action() {
    if std::env::var("GLASS_E2E").ok().as_deref() != Some("1") {
        return;
    }

    let root = workspace_root();
    let _cleanup = TemporaryProjectGuard(root.clone());
    let fixture = LocalHttpFixture::start();
    let fixture_state = root.join(".glass");
    std::fs::create_dir_all(&fixture_state).unwrap();
    std::fs::write(fixture_state.join("e2e-browser-flow"), "enabled").unwrap();
    let fake_core = fake_core_binary_with_mode("browser-flow");
    let mut session = Session::start_with_core_binary(&binary(), &root, 118, 32, Some(&fake_core));
    assert!(session.wait_for("GLASS", Duration::from_secs(8)));
    assert!(
        session.wait_for_screen("CORE  Idle", Duration::from_secs(12)),
        "fake Core did not become ready\n{}",
        session.output_tail()
    );
    let oversized_url = format!(
        "{}/oversized",
        fixture.url.trim_end_matches("/fixture.html")
    );
    let prompt = format!(
        "Run the local native browser fixture flow for {oversized_url} and {}.",
        fixture.url
    );
    session.send_slowly(prompt.as_bytes(), Duration::from_millis(5));
    assert!(session.wait_for_composer_text("fixture.html.", Duration::from_secs(8)));
    session.send(b"\r");
    let results_path = fixture_state.join("e2e-browser-flow-results.jsonl");
    let deadline = Instant::now() + Duration::from_secs(90);
    loop {
        let completed_calls = std::fs::read_to_string(&results_path)
            .map(|contents| contents.lines().count())
            .unwrap_or_default();
        if completed_calls == 7 || Instant::now() >= deadline {
            assert_eq!(
                completed_calls,
                7,
                "scripted Core browser flow did not finish all seven host calls\n{}",
                session.output_tail()
            );
            break;
        }
        session.settle(Duration::from_millis(100));
    }
    session.kill();

    let results = std::fs::read_to_string(results_path)
        .expect("scripted Core records host tool results")
        .lines()
        .map(|line| serde_json::from_str::<serde_json::Value>(line).unwrap())
        .collect::<Vec<_>>();
    let names = results
        .iter()
        .filter_map(|result| result["name"].as_str())
        .collect::<Vec<_>>();
    assert_eq!(
        names,
        [
            "glass.browser.start",
            "glass.browser.navigate",
            "glass.browser.navigate",
            "glass.browser.observe",
            "glass.browser.act",
            "glass.browser.observe",
            "glass.browser.stop",
        ]
    );
    assert_eq!(results[0]["isError"], false);
    assert_eq!(results[1]["isError"], true);
    assert!(
        results[1]["text"]
            .as_str()
            .unwrap()
            .contains("value 4097 exceeds limit 4096"),
        "oversized navigation returned an unexpected error: {}",
        results[1]["text"]
    );
    assert_eq!(
        results[2]["isError"], false,
        "same-session recovery navigation failed: {}",
        results[2]["text"]
    );
    let recovered = serde_json::from_str::<serde_json::Value>(results[2]["text"].as_str().unwrap())
        .expect("recovery navigation result is JSON");
    assert_eq!(recovered["backend"], "native");
    assert_eq!(recovered["url"], fixture.url);
    assert_eq!(results[4]["isError"], false);
    let action = serde_json::from_str::<serde_json::Value>(results[4]["text"].as_str().unwrap())
        .expect("browser act result is JSON");
    assert_eq!(action["backend"], "native");
    assert_eq!(action["status"], "succeeded");
    assert!(
        action["currentRevision"].as_u64().unwrap_or_default()
            > recovered["browserRevision"].as_u64().unwrap_or_default()
    );
    let after_click =
        serde_json::from_str::<serde_json::Value>(results[5]["text"].as_str().unwrap())
            .expect("post-action observation is JSON");
    assert_eq!(after_click["backend"], "native");
    assert_eq!(after_click["browserRevision"], action["currentRevision"]);
    assert_eq!(results[6]["isError"], false);
    drop(fixture);
}

#[test]
fn active_run_queue_steer_reaches_its_run_and_settles_truthfully() {
    if std::env::var("GLASS_E2E").ok().as_deref() != Some("1") {
        return;
    }

    let root = workspace_root();
    let fixture_state = root.join(".glass");
    std::fs::create_dir_all(&fixture_state).unwrap();
    std::fs::write(fixture_state.join("e2e-core-request-log"), "enabled").unwrap();
    std::fs::write(fixture_state.join("e2e-core-active-steer"), "enabled").unwrap();
    let fake_core = fake_core_binary(&root);
    let fixture_guard = FixtureChildGuard::new(fixture_state.join("e2e-core-active-steer-pid"));
    let mut session = Session::start_with_core_binary(&binary(), &root, 100, 30, Some(&fake_core));
    assert!(session.wait_for("GLASS", Duration::from_secs(8)));
    session.wait_for_agent_surface();

    start_core_conversation(&mut session, "queue-owner", "active-run-queue-target");

    send_ctrl_shift_t(&mut session);
    assert!(session.wait_for_screen("PROJECT THREADS", Duration::from_secs(5)));
    assert!(
        session.wait_for("idle", Duration::from_secs(12)),
        "spawned queue target never became ready\n{}",
        session.output_tail()
    );
    session.send(b"\r\r");
    assert!(session.wait_for_screen("CORE  ", Duration::from_secs(5)));
    session.send(b"active-run-queue-target");
    session.send(b"\r");
    let started = fixture_state.join("e2e-core-active-steer-started");
    let deadline = Instant::now() + Duration::from_secs(8);
    while !started.exists() && Instant::now() < deadline {
        session.settle(Duration::from_millis(100));
    }
    assert!(
        started.exists(),
        "fake Core did not hold the target run active\n{}",
        session.output_tail()
    );
    let registry_path = fixture_state.join("threads/registry.json");
    let deadline = Instant::now() + Duration::from_secs(8);
    let active_registry = loop {
        let registry: serde_json::Value =
            serde_json::from_slice(&std::fs::read(&registry_path).unwrap()).unwrap();
        if registry["threads"][0]["sendAttempts"][0]["status"] == "working"
            || Instant::now() >= deadline
        {
            break registry;
        }
        session.settle(Duration::from_millis(100));
    };
    assert_eq!(
        active_registry["threads"][0]["sendAttempts"][0]["status"], "working",
        "the target run must be recorded active before queue steering: {active_registry}"
    );

    send_ctrl_shift_t(&mut session);
    assert!(session.wait_for_screen("PROJECT THREADS", Duration::from_secs(5)));
    assert!(session.wait_for("queue-owner", Duration::from_secs(5)));
    session.send(b"\r\r");
    assert!(session.wait_for_screen("CORE  ", Duration::from_secs(5)));
    session.send(b"\x11");
    assert!(session.wait_for("THREAD FOLLOW-UP QUEUE", Duration::from_secs(5)));
    session.send(b"s");
    session.send(b"steer active queue target");
    session.send(b"\r");
    assert!(
        session.wait_for("steer active queue target", Duration::from_secs(5)),
        "active-run steer row was not added\n{}",
        session.output_tail()
    );

    let deadline = Instant::now() + Duration::from_secs(8);
    let registry = loop {
        let registry: serde_json::Value =
            serde_json::from_slice(&std::fs::read(&registry_path).unwrap()).unwrap();
        let ready = registry["threads"].as_array().is_some_and(|threads| {
            threads.len() == 1
                && threads[0]["followUpQueue"][0]["state"] == "ready"
                && threads[0]["followUpQueue"][0]["mode"] == "steer"
        });
        if ready || Instant::now() >= deadline {
            break registry;
        }
        session.settle(Duration::from_millis(100));
    };
    let thread = &registry["threads"][0];
    let target_run_id = thread["runs"][0]["runId"]
        .as_str()
        .expect("the active run has a stable RunId")
        .to_owned();
    assert_eq!(thread["followUpQueue"][0]["targetRunId"], target_run_id);
    assert_eq!(thread["followUpQueue"][0]["state"], "ready");

    session.settle(Duration::from_millis(300));
    let mut dispatch_started = false;
    for _ in 0..4 {
        session.send(b"\r");
        if session.wait_for("awaiting acknowledgement", Duration::from_secs(2))
            || session.wait_for_screen(
                "accepted · steer active queue target",
                Duration::from_millis(100),
            )
        {
            dispatch_started = true;
            break;
        }
        let registry: serde_json::Value =
            serde_json::from_slice(&std::fs::read(&registry_path).unwrap()).unwrap();
        let still_ready = registry["threads"][0]["followUpQueue"][0]["state"] == "ready";
        let no_steer_attempt = registry["threads"][0]["sendAttempts"]
            .as_array()
            .is_some_and(|attempts| {
                !attempts.iter().any(|attempt| {
                    attempt["mode"] == "steer" && attempt["text"] == "steer active queue target"
                })
            });
        let requests = std::fs::read_to_string(fixture_state.join("e2e-core-requests.jsonl"))
            .expect("fake Core request log is present");
        let no_steer_request = !requests.lines().any(|line| {
            serde_json::from_str::<serde_json::Value>(line)
                .ok()
                .is_some_and(|request| {
                    request["method"] == "turn/steer"
                        && request["params"]["text"] == "steer active queue target"
                })
        });
        assert!(
            still_ready && no_steer_attempt && no_steer_request,
            "only a still-ready row with no attempt or Core request may be dispatched again: {registry}"
        );
        session.settle(Duration::from_millis(300));
    }
    assert!(
        dispatch_started,
        "explicit active-run queue delivery did not start\n{}",
        session.output_tail()
    );
    let received = fixture_state.join("e2e-core-active-steer-received");
    let deadline = Instant::now() + Duration::from_secs(8);
    while !received.exists() && Instant::now() < deadline {
        session.settle(Duration::from_millis(100));
    }
    assert!(
        received.exists(),
        "steering was not delivered while the target prompt remained active\n{}",
        session.output_tail()
    );
    let steer_params: serde_json::Value =
        serde_json::from_slice(&std::fs::read(&received).unwrap()).unwrap();
    assert_eq!(steer_params["sessionId"], "fixture-session");
    assert_eq!(steer_params["text"], "steer active queue target");
    assert_eq!(
        steer_params["context"][0]["value"]["targetRunId"], target_run_id,
        "Core receives Glass context as a typed JSON block"
    );

    let deadline = Instant::now() + Duration::from_secs(10);
    let registry = loop {
        let registry: serde_json::Value =
            serde_json::from_slice(&std::fs::read(&registry_path).unwrap()).unwrap();
        let item_accepted = registry["threads"][0]["followUpQueue"][0]["state"] == "accepted";
        if item_accepted || Instant::now() >= deadline {
            break registry;
        }
        session.settle(Duration::from_millis(100));
    };
    assert_eq!(
        registry["threads"][0]["followUpQueue"][0]["state"], "accepted",
        "positive Core steer acknowledgement should accept the queue row: {registry}"
    );
    let deadline = Instant::now() + Duration::from_secs(8);
    let registry = loop {
        let registry: serde_json::Value =
            serde_json::from_slice(&std::fs::read(&registry_path).unwrap()).unwrap();
        let attempts = registry["threads"][0]["sendAttempts"].as_array();
        let steer_settled = attempts.is_some_and(|attempts| {
            attempts.iter().any(|attempt| {
                attempt["targetRunId"] == target_run_id
                    && attempt["mode"] == "steer"
                    && attempt["status"] == "settled"
            })
        });
        if steer_settled || Instant::now() >= deadline {
            break registry;
        }
        session.settle(Duration::from_millis(100));
    };
    let attempts = registry["threads"][0]["sendAttempts"]
        .as_array()
        .expect("send attempts persist beside the queue");
    assert!(
        attempts.iter().any(|attempt| {
            attempt["targetRunId"] == target_run_id
                && attempt["mode"] == "steer"
                && attempt["status"] == "settled"
        }),
        "the exact turn/steer response must settle its attempt before the original prompt is released: {registry}"
    );
    assert!(
        attempts.iter().any(|attempt| {
            attempt["mode"] == "prompt"
                && attempt["status"] == "working"
                && attempt["targetRunId"] == target_run_id
        }),
        "the held prompt must remain active while the steer response settles: {registry}"
    );
    std::fs::write(
        fixture_state.join("e2e-core-active-steer-release"),
        "release",
    )
    .unwrap();

    let deadline = Instant::now() + Duration::from_secs(12);
    let registry = loop {
        let registry: serde_json::Value =
            serde_json::from_slice(&std::fs::read(&registry_path).unwrap()).unwrap();
        let settled = registry["threads"].as_array().is_some_and(|threads| {
            threads[0]["sendAttempts"]
                .as_array()
                .is_some_and(|attempts| {
                    attempts.len() == 2
                        && attempts
                            .iter()
                            .all(|attempt| attempt["status"] == "settled")
                })
        });
        if settled || Instant::now() >= deadline {
            break registry;
        }
        session.settle(Duration::from_millis(100));
    };
    assert!(
        registry["threads"][0]["sendAttempts"]
            .as_array()
            .is_some_and(|attempts| {
                attempts.len() == 2
                    && attempts
                        .iter()
                        .all(|attempt| attempt["status"] == "settled")
            }),
        "accepted steer should settle only from its correlated response, with both run attempts terminal: {registry}"
    );
    let requests = std::fs::read_to_string(fixture_state.join("e2e-core-requests.jsonl"))
        .expect("fake Core request log is present");
    assert!(
        requests.lines().any(|line| {
            serde_json::from_str::<serde_json::Value>(line)
                .ok()
                .is_some_and(|request| {
                    request["method"] == "turn/steer"
                        && request["params"]["text"] == "steer active queue target"
                        && request["params"]["context"][0]["value"]["targetRunId"] == target_run_id
                })
        }),
        "the active run's exact target must reach Core as a steer"
    );
    session.kill();
    drop(fixture_guard);
    let _ = std::fs::remove_file(fake_core);
    let _ = std::fs::remove_dir_all(root);
}

#[test]
fn ctrl_x_waits_for_core_cancel_settlement_and_keeps_exact_attempt_terminal() {
    if std::env::var("GLASS_E2E").ok().as_deref() != Some("1") {
        return;
    }

    let root = workspace_root();
    let fixture_state = root.join(".glass");
    std::fs::create_dir_all(&fixture_state).unwrap();
    std::fs::write(fixture_state.join("e2e-core-request-log"), "enabled").unwrap();
    let fake_core = fake_core_binary_with_mode("cancel-gated");
    let fixture_guard = FixtureChildGuard::new(fixture_state.join("e2e-core-cancel-gated-pid"));
    let mut session = Session::start_with_core_binary(&binary(), &root, 100, 30, Some(&fake_core));
    assert!(session.wait_for("GLASS", Duration::from_secs(8)));
    session.wait_for_agent_surface();

    start_core_conversation(&mut session, "cancel-owner", "cancel-gated-target");
    assert!(
        session.wait_for_screen("Spawned agent-0002", Duration::from_secs(5)),
        "cancel target did not spawn\n{}",
        session.output_tail()
    );
    send_ctrl_shift_t(&mut session);
    assert!(session.wait_for("PROJECT THREADS", Duration::from_secs(5)));
    assert!(session.wait_for("idle", Duration::from_secs(12)));
    session.send(b"\r\r");
    assert!(session.wait_for_screen("CORE  ", Duration::from_secs(5)));
    session.send(b"cancel-gated-turn");
    session.send(b"\r");

    let started = fixture_state.join("e2e-core-cancel-gated-started");
    let deadline = Instant::now() + Duration::from_secs(8);
    while !started.exists() && Instant::now() < deadline {
        session.settle(Duration::from_millis(100));
    }
    assert!(started.exists(), "fake Core did not hold the active turn");
    let registry_path = fixture_state.join("threads/registry.json");
    let deadline = Instant::now() + Duration::from_secs(8);
    loop {
        let registry: serde_json::Value =
            serde_json::from_slice(&std::fs::read(&registry_path).unwrap()).unwrap();
        if registry["threads"][0]["sendAttempts"][0]["status"] == "working" {
            break;
        }
        assert!(
            Instant::now() < deadline,
            "active attempt did not start: {registry}"
        );
        session.settle(Duration::from_millis(100));
    }

    session.send(b"\x18");
    let deadline = Instant::now() + Duration::from_secs(8);
    let registry = loop {
        let registry: serde_json::Value =
            serde_json::from_slice(&std::fs::read(&registry_path).unwrap()).unwrap();
        if registry["threads"][0]["runs"][0]["classification"] == "cancelled"
            && registry["threads"][0]["sendAttempts"][0]["status"] == "settled"
        {
            break registry;
        }
        assert!(
            Instant::now() < deadline,
            "Ctrl-X did not wait for the exact Core cancellation settlement: {registry}\n{}",
            session.output_tail()
        );
        session.settle(Duration::from_millis(100));
    };
    assert_eq!(
        registry["threads"][0]["sendAttempts"]
            .as_array()
            .unwrap()
            .len(),
        1
    );
    let requests = std::fs::read_to_string(fixture_state.join("e2e-core-requests.jsonl"))
        .expect("fake Core request log is present");
    assert!(
        requests.lines().any(|line| {
            serde_json::from_str::<serde_json::Value>(line)
                .ok()
                .is_some_and(|request| request["method"] == "turn/cancel")
        }),
        "Ctrl-X must send a Core cancellation request"
    );
    session.kill();
    drop(fixture_guard);
    let _ = std::fs::remove_file(fake_core);
    let _ = std::fs::remove_dir_all(root);
}

#[test]
fn follow_up_queue_old_run_retarget_and_review_retry_are_explicit() {
    if std::env::var("GLASS_E2E").ok().as_deref() != Some("1") {
        return;
    }

    let root = workspace_root();
    let fixture_state = root.join(".glass");
    std::fs::create_dir_all(&fixture_state).unwrap();
    std::fs::write(fixture_state.join("e2e-core-request-log"), "enabled").unwrap();
    let fake_core = fake_core_binary(&root);
    let mut session = Session::start_with_core_binary(&binary(), &root, 100, 30, Some(&fake_core));
    assert!(session.wait_for("GLASS", Duration::from_secs(8)));
    session.wait_for_agent_surface();

    start_core_conversation(&mut session, "queue-owner", "retarget-and-review");
    assert!(
        session.wait_for_screen("Spawned agent-0002", Duration::from_secs(5)),
        "queue owner did not spawn\n{}",
        session.output_tail()
    );
    send_ctrl_shift_t(&mut session);
    assert!(session.wait_for("PROJECT THREADS", Duration::from_secs(5)));
    assert!(
        session.wait_for("queue-owner", Duration::from_secs(5)),
        "queue owner did not appear in the project picker\n{}",
        session.output_tail()
    );
    assert!(
        session.wait_for("idle", Duration::from_secs(12)),
        "queue owner did not reach its current idle run\n{}",
        session.output_tail()
    );
    session.send(b"\r\r");
    assert!(session.wait_for_screen("CORE  ", Duration::from_secs(5)));

    let registry_path = fixture_state.join("threads/registry.json");
    let deadline = Instant::now() + Duration::from_secs(8);
    let mut registry = loop {
        let registry: serde_json::Value =
            serde_json::from_slice(&std::fs::read(&registry_path).unwrap()).unwrap();
        if registry["threads"].as_array().is_some_and(|threads| {
            threads.len() == 1
                && threads[0]["runs"]
                    .as_array()
                    .is_some_and(|runs| !runs.is_empty())
        }) || Instant::now() >= deadline
        {
            break registry;
        }
        session.settle(Duration::from_millis(100));
    };
    let thread = &mut registry["threads"][0];
    let current_run_id = thread["runs"][0]["runId"]
        .as_str()
        .expect("the current queue destination has a persisted RunId")
        .to_owned();
    let old_run_id = "run-00000000000000000000000000000000";
    assert_ne!(current_run_id, old_run_id);
    thread["runs"]
        .as_array_mut()
        .expect("run history is persisted")
        .push(serde_json::json!({
            "runId": old_run_id,
            "engine": "glass-core",
            "coreSessionId": null,
            "classification": "completed"
        }));
    thread["followUpQueue"] = serde_json::json!([
        {
            "entryId": "queue-00000000000000000000000000000001",
            "targetRunId": old_run_id,
            "mode": "followUp",
            "text": "old-run row must be retargeted",
            "state": "ready"
        },
        {
            "entryId": "queue-00000000000000000000000000000002",
            "targetRunId": current_run_id,
            "mode": "followUp",
            "text": "review this retry exactly once",
            "state": "needsReview"
        }
    ]);
    thread["sendAttempts"] = serde_json::json!([{
        "attemptId": "attempt-00000000000000000000000000000001",
        "clientMessageId": "queue-00000000000000000000000000000002",
        "targetRunId": current_run_id,
        "mode": "followUp",
        "text": "review this retry exactly once",
        "status": "uncertain",
        "engineRequestId": "fixture-prior-request",
        "createdAtMs": 2
    }]);
    std::fs::write(
        &registry_path,
        serde_json::to_vec_pretty(&registry).unwrap(),
    )
    .unwrap();

    session.send(b"\x11");
    assert!(
        session.wait_for("THREAD FOLLOW-UP QUEUE", Duration::from_secs(5)),
        "the persisted queue did not open\n{}",
        session.output_tail()
    );
    assert!(session.wait_for("old-run row must be retargeted", Duration::from_secs(5)));

    // A stale destination is visible but Enter cannot create an attempt or
    // reach Core. Retargeting is a separate, explicit user action.
    session.send(b"\r");
    assert!(
        session.wait_for("older run", Duration::from_secs(5)),
        "dispatch to the old RunId was not blocked\n{}",
        session.output_tail()
    );
    session.settle(Duration::from_millis(300));
    let blocked: serde_json::Value =
        serde_json::from_slice(&std::fs::read(&registry_path).unwrap()).unwrap();
    assert_eq!(
        blocked["threads"][0]["followUpQueue"][0]["targetRunId"],
        old_run_id
    );
    assert_eq!(
        blocked["threads"][0]["followUpQueue"][0]["state"], "ready",
        "blocked dispatch must leave the old-run row ready for explicit retargeting"
    );
    assert_eq!(
        blocked["threads"][0]["sendAttempts"]
            .as_array()
            .unwrap()
            .len(),
        1,
        "the stale row must not create another attempt"
    );
    let requests_path = fixture_state.join("e2e-core-requests.jsonl");
    let requests = std::fs::read_to_string(&requests_path).unwrap_or_default();
    assert!(
        !requests.contains("old-run row must be retargeted"),
        "a stale queue row reached Core"
    );

    session.send(b"t");
    let deadline = Instant::now() + Duration::from_secs(8);
    let retargeted = loop {
        let registry: serde_json::Value =
            serde_json::from_slice(&std::fs::read(&registry_path).unwrap()).unwrap();
        if registry["threads"][0]["followUpQueue"][0]["targetRunId"] == current_run_id
            && registry["threads"][0]["followUpQueue"][0]["state"] == "ready"
        {
            break registry;
        }
        assert!(
            Instant::now() < deadline,
            "explicit retarget did not persist: {registry}"
        );
        session.settle(Duration::from_millis(100));
    };
    assert_eq!(
        retargeted["threads"][0]["followUpQueue"][0]["targetRunId"],
        current_run_id
    );
    assert_eq!(
        retargeted["threads"][0]["followUpQueue"][0]["state"],
        "ready"
    );

    // The second row models a prior dispatch whose runtime acceptance is
    // unknown. Canceling its duplicate-risk confirmation leaves both the row
    // and attempt ledger untouched; only the later confirmation sends it.
    session.send(b"j");
    session.send(b"\r");
    assert!(
        session.wait_for("RETRY UNRESOLVED DELIVERY?", Duration::from_secs(5)),
        "NeedsReview did not open its retry confirmation\n{}",
        session.output_tail()
    );
    session.clear_output();
    session.send(b"\x1b");
    session.settle(Duration::from_millis(300));
    session.send(b"k");
    session.send(b"j");
    assert!(session.wait_for("review this retry exactly once", Duration::from_secs(5)));
    assert!(
        !session
            .visible_output()
            .contains("RETRY UNRESOLVED DELIVERY?"),
        "Escape must close retry confirmation before another key is handled"
    );
    let cancelled: serde_json::Value =
        serde_json::from_slice(&std::fs::read(&registry_path).unwrap()).unwrap();
    assert_eq!(
        cancelled["threads"][0]["followUpQueue"][1]["state"],
        "needsReview"
    );
    assert_eq!(
        cancelled["threads"][0]["sendAttempts"]
            .as_array()
            .unwrap()
            .len(),
        1
    );
    assert_eq!(
        cancelled["threads"][0]["sendAttempts"][0]["status"], "uncertain",
        "cancel leaves the existing unresolved attempt intact"
    );
    let requests = std::fs::read_to_string(&requests_path).unwrap_or_default();
    assert!(
        !requests.contains("review this retry exactly once"),
        "canceling retry confirmation sent a Core request"
    );

    session.send(b"\r");
    assert!(session.wait_for("RETRY UNRESOLVED DELIVERY?", Duration::from_secs(5)));
    session.send(b"\r");
    // A fast Core can acknowledge before the next frame. Verify the durable
    // acceptance and exact attempt below instead of requiring a transient label.
    let deadline = Instant::now() + Duration::from_secs(12);
    let settled = loop {
        let registry: serde_json::Value =
            serde_json::from_slice(&std::fs::read(&registry_path).unwrap()).unwrap();
        let accepted = registry["threads"][0]["followUpQueue"][1]["state"] == "accepted";
        let attempt_settled = registry["threads"][0]["sendAttempts"]
            .as_array()
            .is_some_and(|attempts| {
                attempts.len() == 2
                    && attempts[0]["status"] == "uncertain"
                    && attempts[1]["targetRunId"] == current_run_id
                    && attempts[1]["text"] == "review this retry exactly once"
                    && attempts[1]["status"] == "settled"
            });
        let queue_target_current =
            registry["threads"][0]["followUpQueue"][1]["targetRunId"] == current_run_id;
        if accepted && attempt_settled && queue_target_current {
            break registry;
        }
        assert!(
            Instant::now() < deadline,
            "confirmed retry did not settle exactly: {registry}"
        );
        session.settle(Duration::from_millis(100));
    };
    let attempts = settled["threads"][0]["sendAttempts"]
        .as_array()
        .expect("retry attempt remains in its thread ledger");
    assert_eq!(attempts.len(), 2, "cancel did not create an extra attempt");
    assert_eq!(
        attempts[0]["attemptId"],
        "attempt-00000000000000000000000000000001"
    );
    assert_ne!(attempts[0]["attemptId"], attempts[1]["attemptId"]);
    assert_eq!(
        attempts[0]["clientMessageId"],
        attempts[1]["clientMessageId"]
    );
    assert_eq!(attempts[0]["status"], "uncertain");
    assert_eq!(attempts[1]["mode"], "prompt");
    assert_eq!(attempts[1]["targetRunId"], current_run_id);
    assert_eq!(
        settled["threads"][0]["followUpQueue"][1]["targetRunId"],
        current_run_id
    );
    assert_eq!(
        settled["threads"][0]["followUpQueue"][1]["mode"],
        "followUp"
    );
    let requests = std::fs::read_to_string(&requests_path).unwrap();
    let retried_requests = requests
        .lines()
        .filter_map(|line| serde_json::from_str::<serde_json::Value>(line).ok())
        .filter(|request| {
            matches!(
                request["method"].as_str(),
                Some("turn/prompt" | "turn/followUp")
            ) && request["params"]["text"] == "review this retry exactly once"
        })
        .collect::<Vec<_>>();
    assert_eq!(
        retried_requests.len(),
        1,
        "only the confirmed retry reaches Core"
    );
    assert_eq!(
        retried_requests[0]["params"]["sessionId"],
        "fixture-session"
    );

    session.kill();
    let _ = std::fs::remove_file(fake_core);
    let _ = std::fs::remove_dir_all(root);
}

#[test]
fn external_harness_catalog_is_discoverable_without_dispatching_a_delegate() {
    if std::env::var("GLASS_E2E").ok().as_deref() != Some("1") {
        return;
    }
    let root = workspace_root();
    let mut session = Session::start(&binary(), &root, 118, 32);
    assert!(
        session.wait_for("GLASS", Duration::from_secs(8)),
        "first frame never rendered"
    );
    session.wait_for_agent_surface();
    session.send(b"/");
    session.send(b"glass harness");
    assert!(session.wait_for("Harness catalog", Duration::from_secs(5)));
    session.send(b"\t");
    assert!(session.wait_for("/glass harness list", Duration::from_secs(5)));
    session.send(b"\r");
    assert!(
        session.wait_for("External harnesses", Duration::from_secs(5)),
        "harness catalog did not render in TUI\n{}",
        session.output_tail()
    );
    session.send(b"/");
    session.send(b"glass harness delegate");
    session.settle(Duration::from_millis(300));
    session.send(b"\t");
    session.send(b"\x1b");
    assert!(
        session.wait_for_composer_text("/glass harness delegate", Duration::from_secs(5)),
        "an unavailable delegation action unexpectedly completed\n{}",
        session.output_tail()
    );
    session.kill();
}

fn open_selected_attention_proposal(session: &mut Session) -> bool {
    let offset = session.buffer.len();
    let deadline = Instant::now() + Duration::from_secs(8);
    session.send(b"\r");
    while Instant::now() < deadline {
        session.settle(Duration::from_millis(200));
        if session.visible_output_from(offset).contains("pair-apply") {
            return true;
        }
        let screen = session.terminal.screen().contents();
        if !screen.contains("ATTENTION INBOX")
            && screen.contains("Review proposal")
            && screen.contains("a-first.txt")
        {
            return true;
        }
        if screen.contains("ATTENTION INBOX") && screen.contains("Cannot verify this") {
            session.send(b"\r");
        }
    }
    false
}

#[test]
fn attention_inbox_keyboard_journey_keeps_composer_and_opens_proposal_context() {
    if std::env::var("GLASS_E2E").ok().as_deref() != Some("1") {
        return;
    }

    // Exercise the normal desktop size and compact layout with a proposal
    // seeded into the isolated project timeline. No provider or service runs.
    for (cols, rows) in [(80, 24), (50, 16)] {
        let root = git_workspace_root();
        let data_home = root.join(".glass/xdg-data");
        seed_attention_proposal(&root, &data_home);
        let fake_core = fake_core_binary(&root);
        let mut session = Session::start_with_data_home_options(
            &binary(),
            &root,
            cols,
            rows,
            Some(&fake_core),
            Some(&data_home),
        );
        assert!(session.wait_for("GLASS", Duration::from_secs(8)));
        if cols <= 50 {
            session.wait_for_agent_surface_with_probe("trusted project");
        } else {
            session.wait_for_agent_surface();
        }
        // Keep a composer draft underneath the asynchronous inbox refresh.
        // Closing the overlay must restore composer input, proven by appending
        // text before reopening the item list.
        assert!(
            session.wait_for("▌", Duration::from_secs(5)),
            "Agent composer was not ready at {cols}x{rows}\n{}",
            session.output_tail()
        );
        session.send(b"draft");
        send_ctrl_shift_a(&mut session);
        assert!(
            session.wait_for("ATTENTION INBOX", Duration::from_secs(5)),
            "keyboard shortcut did not open inbox at {cols}x{rows}\n{}",
            session.output_tail()
        );
        assert!(
            session.wait_for("Review · inbox-review", Duration::from_secs(8)),
            "async inbox refresh did not show the proposal at {cols}x{rows}\n{}",
            session.output_tail()
        );
        session.send(b"\x1b");
        session.send(b"Z");
        assert!(
            session.wait_for("Z", Duration::from_secs(5)),
            "background refresh stole composer input at {cols}x{rows}\n{}",
            session.output_tail()
        );

        // Reopen the inbox and activate its selected item with Enter. It must
        // navigate to the proposal's exact file review context.
        send_ctrl_shift_a(&mut session);
        assert!(
            session.wait_for("ATTENTION INBOX", Duration::from_secs(5)),
            "inbox did not reopen at {cols}x{rows}\n{}",
            session.output_tail()
        );
        assert!(
            session.wait_for("Review · inbox-review", Duration::from_secs(5)),
            "inbox lost the pending proposal at {cols}x{rows}\n{}",
            session.output_tail()
        );
        assert!(
            open_selected_attention_proposal(&mut session),
            "inbox item did not open its proposal review context at {cols}x{rows}\n{}",
            session.output_tail()
        );
        let owning_file_probe = "a-first.txt";
        assert!(
            session.wait_for(owning_file_probe, Duration::from_secs(5)),
            "review context did not select the owning file at {cols}x{rows}\n{}",
            session.output_tail()
        );
        session.kill();
        let _ = std::fs::remove_file(fake_core);
    }
}

#[test]
fn attention_review_keyboard_journey_preserves_uncertain_send_and_exits_cleanly() {
    if std::env::var("GLASS_E2E").ok().as_deref() != Some("1") {
        return;
    }

    let prompt = "attention retry marker";
    for (cols, rows) in [(80, 24), (50, 16)] {
        let root = git_workspace_root();
        let data_home = root.join(".glass/xdg-data");
        seed_attention_proposal(&root, &data_home);
        let fixture_state = root.join(".glass");
        std::fs::create_dir_all(&fixture_state).unwrap();
        std::fs::write(fixture_state.join("e2e-core-request-log"), "enabled").unwrap();
        seed_uncertain_send_attempt(&root, prompt);
        let fake_core = fake_core_binary(&root);
        let mut session = Session::start_with_data_home_options(
            &binary(),
            &root,
            cols,
            rows,
            Some(&fake_core),
            Some(&data_home),
        );
        assert!(session.wait_for("GLASS", Duration::from_secs(8)));
        if cols <= 50 {
            session.wait_for_agent_surface_with_probe("trusted project");
        } else {
            session.wait_for_agent_surface();
        }

        send_ctrl_shift_a(&mut session);
        assert!(
            session.wait_for("ATTENTION INBOX", Duration::from_secs(5)),
            "inbox did not open at {cols}x{rows}\n{}",
            session.output_tail()
        );
        let inbox = session.visible_output();
        assert!(
            inbox.contains("Message delivery uncertain") && inbox.contains("Review · inbox-review"),
            "uncertain send and proposal did not appear together at {cols}x{rows}\n{}",
            session.output_tail()
        );
        assert!(
            inbox.contains(prompt),
            "inbox omitted the saved message at {cols}x{rows}\n{}",
            session.output_tail()
        );
        session.send(b"/uncertain");
        assert!(session.wait_for_screen("Filter 1/2", Duration::from_secs(5)));
        session.send(b"\t");
        assert!(session.wait_for_screen("Next · Inspect thread", Duration::from_secs(5)));
        assert!(session.wait_for_screen("no confirmed delivery outcome", Duration::from_secs(5)));
        session.send(b"\x1b");
        assert!(session.wait_for_screen("Filter 1/2", Duration::from_secs(5)));
        session.send(b"\x1b");
        assert!(session.wait_for_screen("2 items · / filter", Duration::from_secs(5)));
        session.send(b"n"); // From the selected send, wrap to the proposal.
        assert!(session.wait_for_screen("Review · inbox-review", Duration::from_secs(5)));
        send_ctrl_shift_a(&mut session); // Next from the proposal selects the send.
        session.send(b"\r");
        assert!(
            session.wait_for_screen_without("ATTENTION INBOX", Duration::from_secs(5)),
            "opening the uncertain send did not close the inbox at {cols}x{rows}\n{}",
            session.output_tail()
        );
        assert!(session.wait_for("Message delivery uncertain", Duration::from_secs(5)));
        assert!(session.wait_for(prompt, Duration::from_secs(3)));
        let registry_path = fixture_state.join("threads/registry.json");
        let registry: serde_json::Value =
            serde_json::from_slice(&std::fs::read(&registry_path).unwrap()).unwrap();
        assert_eq!(
            registry["threads"][0]["sendAttempts"][0]["status"], "uncertain",
            "opening the attention item must preserve its uncertain ledger state"
        );
        let requests = std::fs::read_to_string(fixture_state.join("e2e-core-requests.jsonl"))
            .expect("fake Core request log is present");
        assert!(
            !requests.contains("\"method\":\"turn/prompt\""),
            "opening an uncertain send must not replay the prompt at {cols}x{rows}: {requests}"
        );

        send_ctrl_shift_a(&mut session);
        assert!(session.wait_for("ATTENTION INBOX", Duration::from_secs(5)));
        assert!(session.wait_for_screen("Review · inbox-review", Duration::from_secs(5)));
        session.send(b"\x1b[A");
        assert!(
            open_selected_attention_proposal(&mut session),
            "proposal review did not open at {cols}x{rows}\n{}",
            session.output_tail()
        );
        let owning_file_probe = "a-first.txt";
        assert!(
            session.wait_for_raw(owning_file_probe, Duration::from_secs(5)),
            "proposal context did not focus its file at {cols}x{rows}\n{}",
            session.output_tail()
        );

        session.send(b"\x03");
        assert!(
            session.wait_for("UNSAVED CHANGES", Duration::from_secs(5)),
            "Ctrl-C did not open the review editor's exit confirmation at {cols}x{rows}\n{}",
            session.output_tail()
        );
        assert!(!session.wait_for_exit(Duration::from_millis(300)));
        session.clear_output();
        session.send(b"\x1b");
        assert!(!session.wait_for_exit(Duration::from_millis(300)));
        session.clear_output();
        session.send(b"\x03");
        assert!(session.wait_for("UNSAVED CHANGES", Duration::from_secs(3)));
        session.send(b"q");
        assert!(
            session.wait_for("UNSAVED EDITOR CHANGES", Duration::from_secs(3)),
            "Q did not open final discard-and-quit confirmation at {cols}x{rows}\n{}",
            session.output_tail()
        );
        session.send(b"\r");
        assert!(
            session.wait_for_exit(Duration::from_secs(5)),
            "confirmed exit did not finish cleanly at {cols}x{rows}\n{}",
            session.output_tail()
        );
        let _ = std::fs::remove_file(fake_core);
        let _ = std::fs::remove_dir_all(root);
    }
}

#[test]
fn thread_diff_review_uses_the_recorded_commit_and_returns_to_the_draft() {
    if std::env::var("GLASS_E2E").ok().as_deref() != Some("1") {
        return;
    }

    let root = git_workspace_root();
    let git = |args: &[&str]| {
        let output = Command::new("git")
            .current_dir(&root)
            .args(args)
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        String::from_utf8(output.stdout).unwrap().trim().to_owned()
    };
    let base = git(&["rev-parse", "HEAD"]);
    std::fs::write(root.join("a-first.txt"), "recorded change marker\n").unwrap();
    git(&["add", "--", "a-first.txt"]);
    git(&["commit", "-m", "recorded fixture change"]);
    let head = git(&["rev-parse", "HEAD"]);
    std::fs::write(root.join("a-first.txt"), "unrelated dirty marker\n").unwrap();
    seed_project_threads(&root);
    let path = root.join(".glass/threads/registry.json");
    let mut registry: serde_json::Value =
        serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
    registry["threads"][1]["lastGitCommit"] = serde_json::Value::String(head.clone());
    std::fs::write(path, serde_json::to_vec(&registry).unwrap()).unwrap();

    let fake_core = fake_core_binary(&root);
    for (cols, rows) in [(80, 24), (50, 16)] {
        let mut session =
            Session::start_with_core_binary(&binary(), &root, cols, rows, Some(&fake_core));
        session.wait_for_agent_surface();
        send_ctrl_shift_t(&mut session);
        assert!(session.wait_for_screen("PROJECT THREADS", Duration::from_secs(5)));
        session.send(b"/SECOND");
        assert!(session.wait_for_screen("Filter 1/3", Duration::from_secs(5)));
        session.send(b"\r");
        assert!(session.wait_for_screen_without("PROJECT THREADS", Duration::from_secs(5)));
        session.send(b"preserved review draft");
        assert!(session.wait_for_composer_text("preserved review draft", Duration::from_secs(5)));
        session.send(b"\x1b[68;6u"); // Ctrl-Shift-D
        assert!(session.wait_for_screen("THREAD DIFF", Duration::from_secs(5)));
        assert!(session.wait_for_screen("recorded change marker", Duration::from_secs(5)));
        assert!(session.wait_for_screen(
            &format!("Base {} · Head {}", &base[..12], &head[..12]),
            Duration::from_secs(5)
        ));
        assert!(
            !session
                .terminal
                .screen()
                .contents()
                .contains("unrelated dirty marker")
        );
        session.send(b"\x1b");
        assert!(session.wait_for_screen_without("THREAD DIFF", Duration::from_secs(5)));
        assert!(session.wait_for_composer_text("preserved review draft", Duration::from_secs(5)));
        session.kill();
    }
    let _ = std::fs::remove_file(fake_core);
    std::fs::remove_dir_all(root).unwrap();
}

#[test]
fn run_menu_runs_the_cargo_test_at_the_editor_cursor_in_real_pty() {
    if std::env::var("GLASS_E2E").ok().as_deref() != Some("1") {
        return;
    }
    let root = workspace_root();
    std::fs::write(
        root.join("Cargo.toml"),
        "[package]\nname = 'e2e'\nversion = '0.1.0'\nedition = '2024'\n[lib]\npath = '00-fixture.rs'\n",
    )
    .unwrap();
    std::fs::write(root.join("00-fixture.rs"),
        "#[test]\nfn other_failure() { panic!(\"other test must not run\"); }\n\n#[test]\nfn cursor_fixture() {}\n"
    ).unwrap();
    std::fs::write(root.join("glass.toml"),
        "[commands]\ncheck = \"cargo check\"\n[dap.sample]\ncommand = \"sample-adapter\"\n[dap.sample.launch]\nprogram = \"fixture\"\n"
    ).unwrap();
    let fake_core = fake_core_binary(&root);
    let mut session = Session::start_with_core_binary(&binary(), &root, 100, 28, Some(&fake_core));
    assert!(session.wait_for("GLASS", Duration::from_secs(8)));
    session.wait_for_agent_surface();
    send_alt_digit(&mut session, b'2');
    assert!(
        session.wait_for_screen("fn cursor_fixture()", Duration::from_secs(8)),
        "{}",
        session.output_tail()
    );
    session.send(b"\r");
    assert!(
        session.wait_for_screen("EDITOR", Duration::from_secs(5)),
        "{}",
        session.output_tail()
    );
    session.send_slowly(b"jjjj", Duration::from_millis(50));
    session.send(b"\x1b[15~");
    assert!(
        session.wait_for_screen("RUN AND DEBUG", Duration::from_secs(5)),
        "{}",
        session.output_tail()
    );
    assert!(
        session.wait_for_screen(
            "Run cargo tests matching cursor_fixture",
            Duration::from_secs(5)
        ),
        "{}",
        session.output_tail()
    );
    assert!(session.wait_for_screen("Run command check", Duration::from_secs(5)));
    assert!(session.wait_for_screen("Debug sample", Duration::from_secs(5)));
    session.send(b"\r");
    assert!(
        session.wait_for_screen("Enter/Y approve", Duration::from_secs(5)),
        "{}",
        session.output_tail()
    );
    session.send(b"y");
    assert!(session.wait_for_screen_without("Enter/Y approve", Duration::from_secs(5)));
    session.send(b"\x1b");
    assert!(session.wait_for_screen("FILES", Duration::from_secs(5)));
    session.send_slowly(b":debug\r", Duration::from_millis(20));
    assert!(
        session.wait_for_screen("cargo · passed", Duration::from_secs(15)),
        "{}",
        session.output_tail()
    );
    assert!(
        session.wait_for_screen("1 cases", Duration::from_secs(5)),
        "{}",
        session.output_tail()
    );
    drop(session);
    std::fs::remove_dir_all(root).unwrap();
}

#[test]
fn run_menu_selects_python_and_parameterized_typescript_tests_in_real_pty() {
    if std::env::var("GLASS_E2E").ok().as_deref() != Some("1") {
        return;
    }
    for (path, source, manifest, line, expected) in [
        (
            "00_math_test.py",
            "import pytest\nclass TestMath:\n @pytest.mark.parametrize('x', [1, 2])\n def test_positive(self, x):\n  assert x > 0\n",
            "pyproject.toml",
            5,
            "TestMath::test_positive",
        ),
        (
            "00_math.test.ts",
            "describe('math', () => {\n test.each([1, 2])('adds %s', (x) => {\n  expect(x).toBe(x);\n });\n});\n",
            "package.json",
            3,
            "adds .*",
        ),
    ] {
        let root = workspace_root();
        let _cleanup = TemporaryProjectGuard(root.clone());
        std::fs::remove_file(root.join("Cargo.toml")).unwrap();
        std::fs::write(root.join(path), source).unwrap();
        std::fs::write(
            root.join(manifest),
            if manifest == "package.json" {
                r#"{"scripts":{"test":"vitest run"}}"#
            } else {
                "[tool.pytest.ini_options]\n"
            },
        )
        .unwrap();
        let fake = fake_core_binary(&root);
        let mut session = Session::start_with_core_binary(&binary(), &root, 120, 30, Some(&fake));
        session.wait_for_agent_surface();
        send_alt_digit(&mut session, b'2');
        assert!(session.wait_for_screen(path, Duration::from_secs(8)));
        session.send(b"\r");
        assert!(session.wait_for_screen("EDITOR", Duration::from_secs(8)));
        for _ in 1..line {
            session.send(b"j");
        }
        assert!(session.wait_for_screen(&format!("Ln {line}"), Duration::from_secs(5)));
        session.send(b"\x1b[15~");
        assert!(
            session.wait_for_screen(expected, Duration::from_secs(8)),
            "{}",
            session.output_tail()
        );
        capture_pty_frame(
            if manifest == "package.json" {
                "cursor-typescript"
            } else {
                "cursor-python"
            },
            120,
            30,
            &session.buffer,
        );
        session.send(b"\r");
        assert!(
            session.wait_for_screen("Enter/Y approve", Duration::from_secs(5)),
            "{}",
            session.output_tail()
        );
        session.send(b"n");
        assert_eq!(std::fs::read_to_string(root.join(path)).unwrap(), source);
    }
}

#[test]
fn editor_breakpoints_and_phone_debug_controls_work_in_real_pty() {
    if std::env::var("GLASS_E2E").ok().as_deref() != Some("1") {
        return;
    }
    let root = workspace_root();
    let _cleanup = TemporaryProjectGuard(root.clone());
    std::fs::write(
        root.join("00-breakpoint.rs"),
        "// first line\nfn breakpoint_fixture() {}\nfn after_step() {}\n",
    )
    .unwrap();
    std::fs::write(
        root.join("glass.toml"),
        r#"
[dap.fixture]
command = "python3"
args = ["adapter.py"]
follow_source = true

[dap.fixture.launch]
program = "fixture"
"#,
    )
    .unwrap();
    std::fs::write(
        root.join("adapter.py"),
        r#"
import json
import sys

def send(message):
    raw = json.dumps(message).encode()
    sys.stdout.buffer.write(f"Content-Length: {len(raw)}\r\n\r\n".encode() + raw)
    sys.stdout.buffer.flush()

def reply(request, body=None):
    send({"type": "response", "request_seq": request["seq"], "command": request["command"],
          "success": True, "body": body or {}})

launch = None
configured = False
stopped_line = 2
while header := sys.stdin.buffer.readline():
    length = int(header.split(b":")[1].strip())
    assert sys.stdin.buffer.readline() == b"\r\n"
    request = json.loads(sys.stdin.buffer.read(length))
    command = request["command"]
    if command == "initialize":
        reply(request, {"supportsConfigurationDoneRequest": True, "supportsConditionalBreakpoints": True, "supportsHitConditionalBreakpoints": True})
    elif command == "launch":
        launch = request
        send({"type": "event", "event": "initialized"})
    elif command == "setBreakpoints":
        arguments = request["arguments"]
        assert arguments["source"]["path"].endswith("/00-breakpoint.rs")
        assert [item["line"] for item in arguments["breakpoints"]] == [1, 2]
        if arguments["breakpoints"][1].get("condition"):
            assert arguments["breakpoints"][1]["condition"] == "count > 1"
            assert arguments["breakpoints"][1]["hitCondition"] == "2"
        configured = True
        reply(request, {"breakpoints": [{"id": 1, "line": 1, "verified": False}, {"id": 2, "line": 2, "verified": True}]})
    elif command == "configurationDone":
        assert configured and launch
        reply(request)
        reply(launch)
        send({"type": "event", "event": "stopped", "body": {"threadId": 1}})
    elif command == "stackTrace":
        reply(request, {"stackFrames": [
            {"id": 10, "name": "callee", "source": {"path": "00-breakpoint.rs"}, "line": stopped_line},
            {"id": 20, "name": "caller", "source": {"path": "00-breakpoint.rs"}, "line": 1},
        ]})
    elif command == "scopes":
        reply(request, {"scopes": [{"name": "Locals", "variablesReference": request["arguments"]["frameId"]}]})
    elif command == "variables":
        reference = request["arguments"]["variablesReference"]
        variables = {
            10: [{"name": "count", "value": str(stopped_line)},
                 {"name": "payload", "value": "Payload", "variablesReference": 30}],
            20: [{"name": "caller_value", "value": str(stopped_line)}],
            30: [{"name": "items", "value": "[1 item]", "variablesReference": 31}],
            31: [{"name": "[0]", "value": "ready"}],
        }
        reply(request, {"variables": variables[reference]})
    elif command == "evaluate":
        arguments = request["arguments"]
        assert arguments["context"] == "watch"
        assert arguments["expression"] in ("count + 1", "bad")
        if arguments["expression"] == "bad":
            send({"type": "response", "request_seq": request["seq"], "command": command, "success": False, "message": "unknown expression"})
        else:
            reply(request, {"result": str(stopped_line + (1 if arguments.get("frameId") == 10 else 11)), "variablesReference": 0})
    elif command in ("next", "stepIn", "stepOut", "continue"):
        assert request["arguments"]["threadId"] == 1
        reply(request)
        send({"type": "event", "event": "continued", "body": {"threadId": 1}})
        if command != "continue":
            stopped_line = 3 if stopped_line == 2 else 2
            send({"type": "event", "event": "stopped", "body": {"threadId": 1}})
    elif command == "disconnect":
        reply(request)
        break
"#,
    )
    .unwrap();
    let fake_core = fake_core_binary(&root);
    let data_home = root.with_extension("breakpoint-test-data");
    let _data_cleanup = TemporaryProjectGuard(data_home.clone());
    let start_code = || {
        let mut session = Session::start_with_data_home_options(
            &binary(),
            &root,
            100,
            28,
            Some(&fake_core),
            Some(&data_home),
        );
        assert!(session.wait_for("GLASS", Duration::from_secs(8)));
        session.wait_for_agent_surface();
        send_alt_digit(&mut session, b'2');
        assert!(
            session.wait_for_screen("fn breakpoint_fixture()", Duration::from_secs(8)),
            "{}",
            session.output_tail()
        );
        session.send(b"\r");
        assert!(
            session.wait_for_screen("EDITOR", Duration::from_secs(5)),
            "{}",
            session.output_tail()
        );
        session
    };
    let mut session = start_code();
    session.send_slowly(b" db", Duration::from_millis(60));
    assert!(
        session.wait_for_screen("○  1", Duration::from_secs(5)),
        "{}",
        session.output_tail()
    );
    session.send_slowly(b"j", Duration::from_millis(50));
    assert!(
        session.wait_for_screen("Ln 2 · Col 1", Duration::from_secs(5)),
        "{}",
        session.output_tail()
    );
    session.send(b"\x1b[20~");
    assert!(
        session.wait_for_screen("○  2", Duration::from_secs(5)),
        "{}",
        session.output_tail()
    );
    drop(session);

    let mut session = start_code();
    assert!(
        session.wait_for_screen("○  1", Duration::from_secs(5)),
        "{}",
        session.output_tail()
    );
    assert!(
        session.wait_for_screen("○  2", Duration::from_secs(5)),
        "{}",
        session.output_tail()
    );
    session.set_window(42, 26);
    session.send_slowly(b" dr", Duration::from_millis(80));
    assert!(
        session.wait_for_screen("Debug fixture", Duration::from_secs(5)),
        "{}",
        session.output_tail()
    );
    session.send_slowly(b"j\r", Duration::from_millis(80));
    assert!(
        session.wait_for_screen("Enter/Y approve", Duration::from_secs(5)),
        "{}",
        session.output_tail()
    );
    session.send(b"y");
    assert!(
        session.wait_for_screen("●  2", Duration::from_secs(12)),
        "{}",
        session.output_tail()
    );
    assert!(
        session.wait_for_screen("○  1", Duration::from_secs(5)),
        "{}",
        session.output_tail()
    );
    session.send_slowly(b" dt", Duration::from_millis(70));
    assert!(
        session.wait_for_screen("BREAKPOINT CONDITIONS", Duration::from_secs(8)),
        "{}",
        session.output_tail()
    );
    assert!(session.wait_for_screen_without("Working…", Duration::from_secs(8)));
    session.send(b"\x1b[200~count > 1\x1b[201~\t2\r");
    assert!(
        session.wait_for_screen("saved and verified", Duration::from_secs(8)),
        "{}",
        session.output_tail()
    );
    capture_pty_frame("breakpoint-conditions", 42, 26, &session.buffer);
    session.send(b"\x1b");
    assert!(session.wait_for_screen("EDITOR", Duration::from_secs(5)));
    session.send_slowly(b" dw", Duration::from_millis(70));
    assert!(
        session.wait_for_screen("WATCH EXPRESSIONS", Duration::from_secs(8)),
        "{}",
        session.output_tail()
    );
    assert!(session.wait_for_screen("No watches", Duration::from_secs(8)));
    session.send(b"a");
    session.send(b"\x1b[200~count + 1\x1b[201~\r");
    assert!(
        session.wait_for_screen("count + 1 = 3", Duration::from_secs(8)),
        "{}",
        session.output_tail()
    );
    session.send(b"j");
    assert!(
        session.wait_for_screen("count + 1 = 13", Duration::from_secs(8)),
        "{}",
        session.output_tail()
    );
    session.send(b"k");
    assert!(session.wait_for_screen("count + 1 = 3", Duration::from_secs(8)));
    session.send(b"a");
    session.send(b"bad\r");
    assert!(
        session.wait_for_screen("unknown expression", Duration::from_secs(8)),
        "{}",
        session.output_tail()
    );
    session.send(b"dx");
    assert!(session.wait_for_screen_without("bad =", Duration::from_secs(8)));
    capture_pty_frame("code-watches", 42, 26, &session.buffer);
    session.send(b"q");
    assert!(session.wait_for_screen("EDITOR", Duration::from_secs(5)));
    session.send_slowly(b" dv", Duration::from_millis(70));
    assert!(
        session.wait_for_screen("count = 2", Duration::from_secs(8)),
        "{}",
        session.output_tail()
    );
    session.send_slowly(b"dl", Duration::from_millis(70));
    assert!(
        session.wait_for_screen("items = [1 item]", Duration::from_secs(8)),
        "{}",
        session.output_tail()
    );
    session.send(b"l");
    assert!(
        session.wait_for_screen("[0] = ready", Duration::from_secs(8)),
        "{}",
        session.output_tail()
    );
    session.send_slowly(b"hh", Duration::from_millis(70));
    assert!(
        session.wait_for_screen("payload = Payload", Duration::from_secs(5)),
        "{}",
        session.output_tail()
    );
    session.send(b"j");
    assert!(
        session.wait_for_screen("caller_value = 2", Duration::from_secs(8)),
        "{}",
        session.output_tail()
    );
    session.send(b"\r");
    assert!(
        session.wait_for_screen("Ln 1 · Col 1", Duration::from_secs(5)),
        "{}",
        session.output_tail()
    );

    for (keys, confirmation, line) in [
        (b" dn".as_slice(), "Step over", 3),
        (b" di".as_slice(), "Step in", 2),
        (b" do".as_slice(), "Step out", 3),
    ] {
        session.send_slowly(keys, Duration::from_millis(70));
        assert!(
            session.wait_for_screen(confirmation, Duration::from_secs(5)),
            "{}",
            session.output_tail()
        );
        session.send(b"y");
        assert!(
            session.wait_for_screen(&format!("Ln {line} · Col 1"), Duration::from_secs(8)),
            "{}",
            session.output_tail()
        );
    }
    session.send_slowly(b" dw", Duration::from_millis(70));
    assert!(
        session.wait_for_screen("count + 1 = 4", Duration::from_secs(8)),
        "{}",
        session.output_tail()
    );
    session.send(b"q");
    assert!(session.wait_for_screen("EDITOR", Duration::from_secs(5)));
    session.send(b"\x0b");
    session.send_slowly(b"Inspect stack and locals\r", Duration::from_millis(35));
    assert!(
        session.wait_for_screen("count = 3", Duration::from_secs(8)),
        "{}",
        session.output_tail()
    );
    session.send(b"q");
    assert!(session.wait_for_screen("EDITOR", Duration::from_secs(5)));
    session.send_slowly(b" dc", Duration::from_millis(70));
    assert!(
        session.wait_for_screen("Continue stopped thread", Duration::from_secs(5)),
        "{}",
        session.output_tail()
    );
    session.send(b"y");
    assert!(
        session.wait_for_screen("Space d Debug actions · Esc back", Duration::from_secs(8)),
        "{}",
        session.output_tail()
    );
    drop(session);
    let mut session = start_code();
    session.send_slowly(b" dw", Duration::from_millis(70));
    assert!(
        session.wait_for_screen("count + 1 = no stopped frame", Duration::from_secs(8)),
        "{}",
        session.output_tail()
    );
    assert!(session.terminal.screen().contents().contains("[UNAVAIL]"));
    assert!(!session.terminal.screen().contents().contains("bad ="));
}

#[test]
fn problems_opens_build_error_source_and_can_rerun_its_suite_in_real_pty() {
    if std::env::var("GLASS_E2E").ok().as_deref() != Some("1") {
        return;
    }
    let root = git_workspace_root();
    std::fs::create_dir(root.join("src")).unwrap();
    std::fs::write(
        root.join("src/main.rs"),
        "fn main() {\n    let _ = 1;\n    GLASS_UNKNOWN_BINDING;\n}\n",
    )
    .unwrap();
    let fake_core = fake_core_binary(&root);
    let mut session = Session::start_with_core_binary(&binary(), &root, 100, 28, Some(&fake_core));
    assert!(session.wait_for("GLASS", Duration::from_secs(8)));
    session.wait_for_agent_surface();
    send_alt_digit(&mut session, b'2');
    assert!(
        session.wait_for_screen("Cargo.toml", Duration::from_secs(5)),
        "{}",
        session.output_tail()
    );
    session.send_slowly(
        b":test run problems-fixture cargo\r",
        Duration::from_millis(20),
    );
    assert!(
        session.wait_for_screen("one-use confirmation required", Duration::from_secs(5)),
        "{}",
        session.output_tail()
    );
    let offset = session.buffer.len();
    session.send(b"y");
    assert!(session.wait_for_output_after(offset, "glass.test.run", Duration::from_secs(8)));
    send_alt_digit(&mut session, b'2');
    session.send(b"\x1b[77;6u");
    assert!(
        session.wait_for_screen("PROBLEMS", Duration::from_secs(5)),
        "{}",
        session.output_tail()
    );
    assert!(
        session.wait_for_screen("src/main.rs:3", Duration::from_secs(15)),
        "{}",
        session.output_tail()
    );
    session.send(b"\r");
    assert!(
        session.wait_for_screen("Ln 3 · Col 1", Duration::from_secs(5)),
        "{}",
        session.output_tail()
    );
    session.send(b"\x1b[77;6u");
    assert!(session.wait_for_screen("PROBLEMS", Duration::from_secs(5)));
    session.send(b"r");
    assert!(
        session.wait_for_screen("Rerun test suite cargo", Duration::from_secs(5)),
        "{}",
        session.output_tail()
    );
    drop(session);
    std::fs::remove_dir_all(root).unwrap();
}

#[test]
fn git_recovery_stages_a_saved_resolution_and_continues_a_merge_in_real_pty() {
    if std::env::var("GLASS_E2E").ok().as_deref() != Some("1") {
        return;
    }
    let root = git_workspace_root();
    let git = |args: &[&str]| {
        Command::new("git")
            .current_dir(&root)
            .args(args)
            .output()
            .unwrap()
    };
    let branch = String::from_utf8(git(&["branch", "--show-current"]).stdout).unwrap();
    assert!(git(&["switch", "-c", "recovery-fixture"]).status.success());
    let file = root.join("a-first.txt");
    std::fs::write(&file, "INCOMING_RECOVERY_VERSION\n").unwrap();
    assert!(git(&["commit", "-qam", "incoming"]).status.success());
    assert!(git(&["switch", branch.trim()]).status.success());
    std::fs::write(&file, "CURRENT_RECOVERY_VERSION\n").unwrap();
    assert!(git(&["commit", "-qam", "current"]).status.success());
    assert!(!git(&["merge", "recovery-fixture"]).status.success());
    let fake_core = fake_core_binary(&root);
    let mut session = Session::start_with_core_binary(&binary(), &root, 100, 28, Some(&fake_core));
    assert!(session.wait_for("GLASS", Duration::from_secs(8)));
    session.wait_for_agent_surface();
    send_alt_digit(&mut session, b'5');
    session.send(b"u");
    assert!(
        session.wait_for_screen("merge · 1 unresolved", Duration::from_secs(8)),
        "{}",
        session.output_tail()
    );
    session.send(b"\t\t");
    assert!(
        session.wait_for_screen("INCOMING_RECOVERY_VERSION", Duration::from_secs(5)),
        "{}",
        session.output_tail()
    );
    std::fs::write(&file, "RESOLVED_RECOVERY_VERSION\n").unwrap();
    session.send(b"s");
    assert!(
        session.wait_for_screen("Stage the saved resolution", Duration::from_secs(5)),
        "{}",
        session.output_tail()
    );
    session.send(b"y");
    assert!(
        session.wait_for_screen("merge · 0 unresolved", Duration::from_secs(8)),
        "{}",
        session.output_tail()
    );
    session.send(b"c");
    assert!(
        session.wait_for_screen("Continue merge", Duration::from_secs(5)),
        "{}",
        session.output_tail()
    );
    session.send(b"y");
    assert!(
        session.wait_for_screen("No active merge", Duration::from_secs(8)),
        "{}",
        session.output_tail()
    );
    assert_eq!(
        git(&["show", "HEAD:a-first.txt"]).stdout,
        b"RESOLVED_RECOVERY_VERSION\n"
    );
    drop(session);
    std::fs::remove_dir_all(root).unwrap();
}

#[test]
fn git_conflict_editor_combines_regions_and_saves_a_reviewed_merge_in_real_pty() {
    if std::env::var("GLASS_E2E").ok().as_deref() != Some("1") {
        return;
    }
    for (width, height) in [(140, 42), (80, 28)] {
        let root = git_workspace_root();
        let _cleanup = TemporaryProjectGuard(root.clone());
        let git = |args: &[&str]| {
            Command::new("git")
                .current_dir(&root)
                .args(args)
                .output()
                .unwrap()
        };
        let source = root.join("a-first.txt");
        let middle =
            "common 1\ncommon 2\ncommon 3\ncommon 4\ncommon 5\ncommon 6\ncommon 7\ncommon 8\n";
        let content = |one: &str, two: &str| format!("header\n{one}\n{middle}{two}\nfooter\n");
        std::fs::write(&source, content("BASE_ONE", "BASE_TWO")).unwrap();
        assert!(
            git(&["commit", "-qam", "base conflict regions"])
                .status
                .success()
        );
        let branch = String::from_utf8(git(&["branch", "--show-current"]).stdout).unwrap();
        assert!(git(&["switch", "-c", "conflict-topic"]).status.success());
        std::fs::write(&source, content("THEIRS_ONE", "THEIRS_TWO")).unwrap();
        assert!(
            git(&["commit", "-qam", "incoming regions"])
                .status
                .success()
        );
        assert!(git(&["switch", branch.trim()]).status.success());
        std::fs::write(&source, content("OURS_ONE", "OURS_TWO")).unwrap();
        assert!(git(&["commit", "-qam", "current regions"]).status.success());
        assert!(
            !git(&["-c", "merge.conflictStyle=diff3", "merge", "conflict-topic"])
                .status
                .success()
        );
        let conflicted = std::fs::read_to_string(&source).unwrap();
        let fake_core = fake_core_binary(&root);
        let mut session =
            Session::start_with_core_binary(&binary(), &root, width, height, Some(&fake_core));
        assert!(session.wait_for("GLASS", Duration::from_secs(8)));
        session.wait_for_agent_surface();
        send_alt_digit(&mut session, b'5');
        session.send(b"u");
        assert!(
            session.wait_for_screen("Conflict 1/2", Duration::from_secs(10)),
            "{}",
            session.output_tail()
        );
        if width >= 120 {
            assert!(session.wait_for_screen("Ours · current stage 2", Duration::from_secs(5)));
            assert!(session.wait_for_screen("Theirs · incoming stage 3", Duration::from_secs(5)));
        } else {
            session.send(b"\t");
            assert!(session.wait_for_screen("OURS_ONE", Duration::from_secs(5)));
            session.send(b"\t");
            assert!(session.wait_for_screen("THEIRS_ONE", Duration::from_secs(5)));
            session.send(b"\t");
            assert!(session.wait_for_screen("<<<<<<<", Duration::from_secs(5)));
        }
        assert!(session.wait_for_screen("Merged result", Duration::from_secs(5)));
        capture_pty_frame("git-conflict-editor", width, height, &session.buffer);
        session.send(b"s");
        assert!(session.wait_for_screen("Stage the saved resolution", Duration::from_secs(5)));
        session.send(b"y");
        assert!(
            session.wait_for_screen("Resolve all conflict markers", Duration::from_secs(8)),
            "{}",
            session.output_tail()
        );
        session.send(b"b");
        assert!(
            session.wait_for_screen("Conflict 1/1", Duration::from_secs(8)),
            "{}",
            session.output_tail()
        );
        assert_eq!(std::fs::read_to_string(&source).unwrap(), conflicted);
        session.send(b"2");
        assert!(
            session.wait_for_screen("No conflict regions", Duration::from_secs(8)),
            "{}",
            session.output_tail()
        );
        session.send(b"w");
        assert!(session.wait_for_screen("Save merged result", Duration::from_secs(5)));
        session.send(b"y");
        assert!(
            session.wait_for_screen("Merged result saved", Duration::from_secs(8)),
            "{}",
            session.output_tail()
        );
        assert_eq!(
            std::fs::read_to_string(&source).unwrap(),
            content("OURS_ONE\nTHEIRS_ONE", "OURS_TWO")
        );
        session.send(b"\r");
        assert!(
            session.wait_for_screen("EDITOR", Duration::from_secs(8)),
            "{}",
            session.output_tail()
        );
        session.send_slowly(b"i// REVIEWED\r", Duration::from_millis(35));
        session.send(b"\x13");
        let expected = format!(
            "// REVIEWED\n{}",
            content("OURS_ONE\nTHEIRS_ONE", "OURS_TWO")
        );
        let deadline = Instant::now() + Duration::from_secs(6);
        while std::fs::read_to_string(&source).unwrap() != expected && Instant::now() < deadline {
            session.settle(Duration::from_millis(100));
        }
        assert_eq!(
            std::fs::read_to_string(&source).unwrap(),
            expected,
            "{}",
            session.output_tail()
        );
        session.send(b"\x1b");
        session.settle(Duration::from_millis(200));
        session.send(b"\x1b");
        assert!(
            session.wait_for_screen("GIT RECOVERY", Duration::from_secs(8)),
            "{}",
            session.output_tail()
        );
        assert!(session.wait_for_screen("No conflict regions", Duration::from_secs(8)));
        session.send(b"s");
        assert!(session.wait_for_screen("Stage the saved resolution", Duration::from_secs(5)));
        session.send(b"y");
        assert!(
            session.wait_for_screen("merge · 0 unresolved", Duration::from_secs(8)),
            "{}",
            session.output_tail()
        );
        session.send(b"c");
        assert!(session.wait_for_screen("Continue merge", Duration::from_secs(5)));
        session.send(b"y");
        assert!(
            session.wait_for_screen("No active merge", Duration::from_secs(8)),
            "{}",
            session.output_tail()
        );
        assert_eq!(
            git(&["show", "HEAD:a-first.txt"]).stdout,
            expected.as_bytes()
        );
    }
}

#[test]
fn git_blame_reviews_line_commits_and_preserves_unsaved_code_in_real_pty() {
    if std::env::var("GLASS_E2E").ok().as_deref() != Some("1") {
        return;
    }
    for width in [130, 80] {
        let root = git_workspace_root();
        let _cleanup = TemporaryProjectGuard(root.clone());
        let source = root.join("a-first.txt");
        let git = |args: &[&str]| {
            let result = Command::new("git")
                .current_dir(&root)
                .args(args)
                .output()
                .unwrap();
            assert!(
                result.status.success(),
                "{}",
                String::from_utf8_lossy(&result.stderr)
            );
        };
        std::fs::write(&source, "BLAME_ONE\nBLAME_TWO\n").unwrap();
        git(&["commit", "-qam", "blame baseline"]);
        std::fs::write(&source, "BLAME_ONE\nBLAME_CHANGED\n").unwrap();
        git(&["commit", "-qam", "blame changed line"]);
        std::fs::write(&source, "BLAME_ONE\nBLAME_CHANGED\nUNCOMMITTED_LINE\n").unwrap();
        let fake_core = fake_core_binary(&root);
        let mut session =
            Session::start_with_core_binary(&binary(), &root, width, 34, Some(&fake_core));
        session.wait_for_agent_surface();
        send_alt_digit(&mut session, b'5');
        assert!(session.wait_for_screen("a-first.txt", Duration::from_secs(8)));
        session.send(b"b");
        assert!(
            session.wait_for_screen("blame baseline", Duration::from_secs(8)),
            "{}",
            session.output_tail()
        );
        capture_pty_frame("git-blame", width, 34, &session.buffer);
        session.send(b"\x1b[B");
        assert!(session.wait_for_screen("blame changed line", Duration::from_secs(5)));
        session.send(b"\r");
        assert!(
            session.wait_for_screen("COMMIT DIFF", Duration::from_secs(8)),
            "{}",
            session.output_tail()
        );
        assert!(session.wait_for_screen("BLAME_CHANGED", Duration::from_secs(8)));
        session.send(b"\x1b");
        assert!(session.wait_for_screen("GIT BLAME", Duration::from_secs(5)));
        session.send(b"\x1b[B\r");
        assert!(
            session.wait_for_screen("Uncommitted line", Duration::from_secs(5)),
            "{}",
            session.output_tail()
        );
        let changed = "NEW_FIRST\nBLAME_ONE\nBLAME_CHANGED\nUNCOMMITTED_LINE\n";
        std::fs::write(&source, changed).unwrap();
        session.send(b"o");
        assert!(
            session.wait_for_screen("Source changed", Duration::from_secs(5)),
            "{}",
            session.output_tail()
        );
        session.send(b"r");
        assert!(session.wait_for_screen("of 4", Duration::from_secs(8)));
        session.send(b"o");
        assert!(session.wait_for_screen("EDITOR", Duration::from_secs(8)));
        assert!(
            session.wait_for_screen("Ln 3", Duration::from_secs(5)),
            "{}",
            session.output_tail()
        );
        session.send(b"i");
        session.send(b"\x1b[200~UNSAVED_\x1b[201~");
        assert!(
            session.wait_for_screen("UNSAVED_BLAME_CHANGED", Duration::from_secs(8)),
            "{}",
            session.output_tail()
        );
        session.send(b"\x1b");
        session.send(b"\x1b[66;6u");
        assert!(
            session.wait_for_screen("GIT BLAME", Duration::from_secs(8)),
            "{}",
            session.output_tail()
        );
        assert!(
            session.wait_for_screen("UNSAVED_BLAME_CHANGED", Duration::from_secs(8)),
            "{}",
            session.output_tail()
        );
        session.send(b"\x1b");
        assert!(session.wait_for_screen("EDITOR", Duration::from_secs(5)));
        assert!(session.wait_for_screen("UNSAVED_BLAME_CHANGED", Duration::from_secs(5)));
        assert_eq!(std::fs::read_to_string(&source).unwrap(), changed);
    }
}

#[test]
fn git_history_picks_reverts_and_amends_reviewed_commits_in_real_pty() {
    if std::env::var("GLASS_E2E").ok().as_deref() != Some("1") {
        return;
    }
    let root = git_workspace_root();
    let _cleanup = TemporaryProjectGuard(root.clone());
    let git = |args: &[&str]| {
        let result = Command::new("git")
            .current_dir(&root)
            .args(args)
            .output()
            .unwrap();
        assert!(
            result.status.success(),
            "{}",
            String::from_utf8_lossy(&result.stderr)
        );
        String::from_utf8(result.stdout).unwrap()
    };
    git(&["restore", "."]);
    std::fs::write(root.join(".git/info/exclude"), ".glass/\n").unwrap();
    let branch = git(&["branch", "--show-current"]);
    git(&["switch", "-c", "topic"]);
    std::fs::write(root.join("picked.txt"), "PICKED_PAYLOAD\n").unwrap();
    git(&["add", "picked.txt"]);
    git(&["commit", "-qm", "topic payload"]);
    git(&["switch", branch.trim()]);
    let fake = fake_core_binary(&root);
    let mut session = Session::start_with_core_binary(&binary(), &root, 100, 32, Some(&fake));
    session.wait_for_agent_surface();
    send_alt_digit(&mut session, b'5');
    session.send(b"l");
    assert!(session.wait_for_screen("GIT HISTORY", Duration::from_secs(8)));
    assert!(session.wait_for_screen("initial", Duration::from_secs(8)));
    session.send(b"\t\x1b[B\x1b[B\r");
    assert!(session.wait_for_screen("topic payload", Duration::from_secs(8)));
    session.send(b"\x10");
    assert!(
        session.wait_for_screen("Cherry-pick", Duration::from_secs(8)),
        "{}",
        session.output_tail()
    );
    assert!(session.wait_for_screen("PICKED_PAYLOAD", Duration::from_secs(5)));
    session.send(b"\r");
    assert!(session.wait_for_screen("Apply this reviewed operation", Duration::from_secs(5)));
    capture_pty_frame("commit-action", 100, 32, &session.buffer);
    session.send(b"y");
    assert!(
        session.wait_for_screen("Cherry-pick completed", Duration::from_secs(8)),
        "{}",
        session.output_tail()
    );
    assert_eq!(
        std::fs::read_to_string(root.join("picked.txt")).unwrap(),
        "PICKED_PAYLOAD\n"
    );
    assert!(session.wait_for_screen("topic payload", Duration::from_secs(8)));
    session.send(b"\x12");
    assert!(session.wait_for_screen("Creates a new commit reversing", Duration::from_secs(8)));
    session.send(b"\r");
    assert!(session.wait_for_screen("Apply this reviewed operation", Duration::from_secs(5)));
    session.send(b"y");
    assert!(
        session.wait_for_screen("Revert completed", Duration::from_secs(8)),
        "{}",
        session.output_tail()
    );
    assert!(!root.join("picked.txt").exists());
    assert!(session.wait_for_screen("topic payload", Duration::from_secs(8)));
    session.send(b"\t\x1b[A\x1b[A\r");
    assert!(session.wait_for_screen("Revert \"topic payload\"", Duration::from_secs(8)));
    session.send(b"\x01");
    assert!(
        session.wait_for_screen("Rewrites HEAD", Duration::from_secs(8)),
        "{}",
        session.output_tail()
    );
    session.send(b"\t\x15");
    session.send(b"\x1b[200~amended from history\x1b[201~");
    session.send(b"\r\r");
    assert!(session.wait_for_screen("Apply this reviewed operation", Duration::from_secs(5)));
    session.send(b"y");
    assert!(
        session.wait_for_screen("Amend completed", Duration::from_secs(8)),
        "{}",
        session.output_tail()
    );
    assert_eq!(
        git(&["log", "-1", "--format=%s"]).trim(),
        "amended from history"
    );
}

#[test]
fn git_history_rebases_a_reviewed_plan_with_undo_reference_in_real_pty() {
    if std::env::var("GLASS_E2E").ok().as_deref() != Some("1") {
        return;
    }
    let root = git_workspace_root();
    let _cleanup = TemporaryProjectGuard(root.clone());
    let git = |args: &[&str]| {
        let output = Command::new("git")
            .current_dir(&root)
            .args(args)
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        String::from_utf8(output.stdout).unwrap()
    };
    git(&["restore", "."]);
    std::fs::write(root.join(".git/info/exclude"), ".glass/\n").unwrap();
    for name in ["one", "two", "three", "four"] {
        std::fs::write(root.join(name), name).unwrap();
        git(&["add", name]);
        git(&["commit", "-qm", name]);
    }
    let head = git(&["rev-parse", "HEAD"]);
    let fake = fake_core_binary(&root);
    let mut session = Session::start_with_core_binary(&binary(), &root, 110, 34, Some(&fake));
    session.wait_for_agent_surface();
    send_alt_digit(&mut session, b'5');
    session.send(b"l");
    assert!(session.wait_for_screen("initial", Duration::from_secs(8)));
    session.send(b"\x1b[B\x1b[B\x1b[B\x1b[B\x05");
    assert!(
        session.wait_for_screen("Undo ref", Duration::from_secs(8)),
        "{}",
        session.output_tail()
    );
    session.send(b"r\x15");
    session.send(b"\x1b[200~reworded one\x1b[201~\r");
    session.send(b"jJsjd");
    assert!(session.wait_for_screen("squash", Duration::from_secs(5)));
    capture_pty_frame("rebase-plan", 110, 34, &session.buffer);
    session.send(b"\r");
    assert!(session.wait_for_screen("Rewrite this local history", Duration::from_secs(5)));
    assert_eq!(git(&["rev-parse", "HEAD"]), head);
    session.send(b"y");
    assert!(
        session.wait_for_screen("Rebase completed", Duration::from_secs(15)),
        "{}",
        session.output_tail()
    );
    assert_eq!(
        git(&["log", "-2", "--format=%s"]).trim(),
        "three\nreworded one"
    );
    assert!(root.join("two").exists());
    assert!(!root.join("four").exists());
    assert_eq!(
        git(&["rev-parse", &format!("refs/glass/undo/{}", head.trim())]),
        head
    );
}

#[test]
fn git_history_filters_commits_and_returns_from_diffs_in_real_pty() {
    if std::env::var("GLASS_E2E").ok().as_deref() != Some("1") {
        return;
    }
    let root = git_workspace_root();
    let run_git = |args: &[&str]| {
        assert!(
            Command::new("git")
                .current_dir(&root)
                .args(args)
                .status()
                .unwrap()
                .success()
        );
    };
    run_git(&["branch", "00-review-base"]);
    std::fs::write(root.join("a-first.txt"), "COMMITTED_HISTORY_LINE\n").unwrap();
    run_git(&["add", "a-first.txt"]);
    run_git(&["commit", "-qm", "history fixture change"]);
    let fake_core = fake_core_binary(&root);
    let mut session = Session::start_with_core_binary(&binary(), &root, 100, 28, Some(&fake_core));
    assert!(session.wait_for("GLASS", Duration::from_secs(8)));
    session.wait_for_agent_surface();
    send_alt_digit(&mut session, b'5');
    session.send(b"l");
    assert!(
        session.wait_for_screen("GIT HISTORY", Duration::from_secs(5)),
        "{}",
        session.output_tail()
    );
    assert!(
        session.wait_for_screen("history fixture change", Duration::from_secs(8)),
        "{}",
        session.output_tail()
    );
    session.send(b"fixture");
    assert!(session.wait_for_screen("1 commits", Duration::from_secs(5)));
    session.send(b"\r");
    assert!(session.wait_for_screen("COMMIT DIFF", Duration::from_secs(5)));
    assert!(
        session.wait_for_screen("+COMMITTED_HISTORY_LINE", Duration::from_secs(5)),
        "{}",
        session.output_tail()
    );
    session.send(b"\x1b");
    assert!(session.wait_for_screen("Filter fixture", Duration::from_secs(5)));
    session.send(b"\t");
    assert!(session.wait_for_screen("GIT BRANCHES", Duration::from_secs(5)));
    assert!(session.wait_for_screen("00-review-base", Duration::from_secs(5)));
    session.send(b"\x1b[Bc");
    assert!(
        session.wait_for_screen("BRANCH DIFF", Duration::from_secs(5)),
        "{}",
        session.output_tail()
    );
    assert!(session.wait_for_screen("-COMMITTED_HISTORY_LINE", Duration::from_secs(5)));
    session.send(b"\x1b");
    assert!(session.wait_for_screen("GIT BRANCHES", Duration::from_secs(5)));
    drop(session);
    std::fs::remove_dir_all(root).unwrap();
}

#[test]
fn git_worktrees_create_open_and_remove_clean_checkout_in_real_pty() {
    if std::env::var("GLASS_E2E").ok().as_deref() != Some("1") {
        return;
    }
    let root = git_workspace_root();
    let _cleanup = TemporaryProjectGuard(root.clone());
    let git = |args: &[&str]| {
        let result = Command::new("git")
            .current_dir(&root)
            .args(args)
            .output()
            .unwrap();
        assert!(
            result.status.success(),
            "{}",
            String::from_utf8_lossy(&result.stderr)
        );
        String::from_utf8(result.stdout).unwrap()
    };
    let fake_core = fake_core_binary(&root);
    let mut session = Session::start_with_core_binary(&binary(), &root, 110, 35, Some(&fake_core));
    assert!(session.wait_for("GLASS", Duration::from_secs(8)));
    session.wait_for_agent_surface();
    send_alt_digit(&mut session, b'5');
    session.send(b"l");
    assert!(session.wait_for_screen("GIT HISTORY", Duration::from_secs(8)));
    session.send_slowly(b"\tw", Duration::from_millis(70));
    assert!(
        session.wait_for_screen("GIT WORKTREES", Duration::from_secs(8)),
        "{}",
        session.output_tail()
    );
    assert!(session.wait_for_screen_without("Loading worktree operation…", Duration::from_secs(8)));
    session.send_slowly(
        b"nreview-folder\treview-branch\r",
        Duration::from_millis(40),
    );
    assert!(
        session.wait_for_screen("Enter/Y approve", Duration::from_secs(5)),
        "{}",
        session.output_tail()
    );
    let target = root.join(".glass/worktrees/review-folder");
    assert!(!target.exists());
    session.send(b"y");
    assert!(session.wait_for_screen("Created", Duration::from_secs(10)));
    assert!(
        session.wait_for_screen_without("Loading worktree operation…", Duration::from_secs(10))
    );
    assert!(
        session.wait_for_screen("review-branch", Duration::from_secs(10)),
        "{}",
        session.output_tail()
    );
    assert!(
        session.wait_for_screen("Clean", Duration::from_secs(10)),
        "{}",
        session.output_tail()
    );
    assert_eq!(
        git(&[
            "branch",
            "--list",
            "--format=%(refname:short)",
            "review-branch"
        ])
        .trim(),
        "review-branch"
    );

    session.send(b"j");
    std::fs::write(target.join("dirty.txt"), "keep this work\n").unwrap();
    session.send_slowly(b"dy", Duration::from_millis(70));
    assert!(
        session.wait_for_screen("Worktree has changes", Duration::from_secs(8)),
        "{}",
        session.output_tail()
    );
    assert!(target.join("dirty.txt").exists());
    std::fs::remove_file(target.join("dirty.txt")).unwrap();
    session.send_slowly(b"dy", Duration::from_millis(70));
    assert!(
        session.wait_for_screen("Removed clean worktree", Duration::from_secs(8)),
        "{}",
        session.output_tail()
    );
    assert!(!target.exists());
    assert!(
        session.wait_for_screen_without("Loading worktree operation…", Duration::from_secs(10))
    );
    assert_eq!(
        git(&[
            "branch",
            "--list",
            "--format=%(refname:short)",
            "review-branch"
        ])
        .trim(),
        "review-branch"
    );

    session.send_slowly(
        b"nreview-folder\treview-branch\x02\r",
        Duration::from_millis(40),
    );
    assert!(
        session.wait_for_screen("existing branch", Duration::from_secs(5)),
        "{}",
        session.output_tail()
    );
    session.send(b"y");
    assert!(session.wait_for_screen("Created", Duration::from_secs(10)));
    assert!(
        session.wait_for_screen_without("Loading worktree operation…", Duration::from_secs(10))
    );
    assert!(
        session.wait_for_screen("Clean", Duration::from_secs(10)),
        "{}",
        session.output_tail()
    );
    session.send(b"j");
    assert!(
        session.wait_for_screen("▸ review-branch", Duration::from_secs(8)),
        "new checkout was not selected\n{}",
        session.output_tail()
    );
    session.send(b"\r");
    assert!(
        session.wait_for_screen_without("GIT WORKTREES", Duration::from_secs(12)),
        "{}",
        session.output_tail()
    );
    assert!(
        session.wait_for_screen("review-folder · review-branch", Duration::from_secs(12)),
        "worktree child did not become ready\n{}",
        session.output_tail()
    );
    assert!(target.join(".glass/tasks/scheduler.json").is_file());
    session.send(b"\x03");
    assert!(
        session.wait_for_screen("Enter quit", Duration::from_secs(5)),
        "{}",
        session.output_tail()
    );
    session.send(b"\r");
    assert!(
        session.wait_for_screen("GIT WORKTREES", Duration::from_secs(12)),
        "{}",
        session.output_tail()
    );
    assert!(session.child.try_wait().unwrap().is_none());
    assert!(
        session.wait_for_screen("original workspace resumed", Duration::from_secs(5)),
        "{}",
        session.output_tail()
    );
}

#[test]
fn git_stashes_create_preview_and_apply_the_confirmed_object_in_real_pty() {
    if std::env::var("GLASS_E2E").ok().as_deref() != Some("1") {
        return;
    }
    let root = git_workspace_root();
    let _cleanup = TemporaryProjectGuard(root.clone());
    let git = |args: &[&str]| {
        let result = Command::new("git")
            .current_dir(&root)
            .args(args)
            .output()
            .unwrap();
        assert!(
            result.status.success(),
            "{}",
            String::from_utf8_lossy(&result.stderr)
        );
        String::from_utf8(result.stdout).unwrap()
    };
    git(&["add", "a-first.txt"]);
    std::fs::write(root.join("loose.txt"), "UNTRACKED_STASH_PAYLOAD\n").unwrap();
    let fake_core = fake_core_binary(&root);
    let mut session = Session::start_with_core_binary(&binary(), &root, 100, 40, Some(&fake_core));
    assert!(session.wait_for("GLASS", Duration::from_secs(8)));
    session.wait_for_agent_surface();
    send_alt_digit(&mut session, b'5');
    session.send(b"l");
    assert!(session.wait_for_screen("GIT HISTORY", Duration::from_secs(8)));
    session.send(b"\x13");
    assert!(
        session.wait_for_screen("No stashes", Duration::from_secs(8)),
        "{}",
        session.output_tail()
    );
    session.send(b"u");
    assert!(session.wait_for_screen(
        "Stash tracked and untracked changes",
        Duration::from_secs(5)
    ));
    assert!(root.join("loose.txt").exists());
    session.send(b"y");
    assert!(
        session.wait_for_screen("stash@{0}", Duration::from_secs(8)),
        "{}",
        session.output_tail()
    );
    assert!(!root.join("loose.txt").exists());
    assert!(root.join(".glass/tasks/scheduler.json").is_file());
    let original = git(&["rev-parse", "stash@{0}"]).trim().to_owned();
    assert_eq!(
        git(&["ls-tree", "-r", "--name-only", &format!("{original}^3")]).trim(),
        "loose.txt"
    );
    session.send(b"\r");
    assert!(
        session.wait_for_screen("STASH DIFF", Duration::from_secs(8)),
        "{}",
        session.output_tail()
    );
    assert!(
        session.wait_for_screen("+UNTRACKED_STASH_PAYLOAD", Duration::from_secs(5)),
        "{}",
        session.output_tail()
    );
    session.send(b"a");
    assert!(session.wait_for_screen(&original[..12], Duration::from_secs(5)));
    assert!(session.wait_for_screen("restore index and keep stash", Duration::from_secs(5)));

    std::fs::write(root.join("b-second.txt"), "OTHER_STASH_PAYLOAD\n").unwrap();
    git(&["stash", "push", "-qm", "external insertion"]);
    session.send(b"y");
    assert!(
        session.wait_for_screen("Stash applied and kept in the list", Duration::from_secs(8)),
        "{}",
        session.output_tail()
    );
    assert_eq!(git(&["rev-parse", "stash@{1}"]).trim(), original);
    assert!(git(&["diff", "--cached", "--", "a-first.txt"]).contains("+a-first change"));
    assert_eq!(
        std::fs::read_to_string(root.join("loose.txt")).unwrap(),
        "UNTRACKED_STASH_PAYLOAD\n"
    );
    assert_eq!(
        std::fs::read_to_string(root.join("b-second.txt")).unwrap(),
        "before\nb-second change\n"
    );
}

#[test]
fn git_branch_comparison_reviews_diverged_branches_in_real_pty() {
    if std::env::var("GLASS_E2E").ok().as_deref() != Some("1") {
        return;
    }
    let root = git_workspace_root();
    let _cleanup = TemporaryProjectGuard(root.clone());
    let git = |args: &[&str]| {
        let result = Command::new("git")
            .current_dir(&root)
            .args(args)
            .output()
            .unwrap();
        assert!(
            result.status.success(),
            "{}",
            String::from_utf8_lossy(&result.stderr)
        );
        String::from_utf8(result.stdout).unwrap().trim().to_owned()
    };
    let ancestor = git(&["rev-parse", "HEAD"]);
    git(&["switch", "-c", "00-base"]);
    std::fs::write(root.join("base-only.txt"), "BASE_ONLY_CONTENT\n").unwrap();
    git(&["add", "base-only.txt"]);
    git(&["commit", "-qm", "base exclusive commit"]);
    git(&["switch", "-c", "01-target", &ancestor]);
    std::fs::write(root.join("feature.txt"), "TARGET_FEATURE_CONTENT\n").unwrap();
    std::fs::write(root.join("support.txt"), "TARGET_SUPPORT_CONTENT\n").unwrap();
    git(&["add", "feature.txt", "support.txt"]);
    git(&["commit", "-qm", "target exclusive commit"]);
    let head = git(&["rev-parse", "HEAD"]);
    std::fs::write(root.join("feature.txt"), "WORKTREE_FEATURE_CONTENT\n").unwrap();

    let fake_core = fake_core_binary(&root);
    let mut session = Session::start_with_core_binary(&binary(), &root, 100, 28, Some(&fake_core));
    assert!(session.wait_for("GLASS", Duration::from_secs(8)));
    session.wait_for_agent_surface();
    send_alt_digit(&mut session, b'5');
    session.send(b"l");
    assert!(session.wait_for_screen("target exclusive commit", Duration::from_secs(8)));
    session.send_slowly(b"\tjbjv", Duration::from_millis(65));
    assert!(
        session.wait_for_screen("00-base ← 01-target", Duration::from_secs(8)),
        "{}",
        session.output_tail()
    );
    assert!(
        session.wait_for_screen("Base only 1 · Target only 1", Duration::from_secs(8)),
        "{}",
        session.output_tail()
    );
    assert!(session.wait_for_screen("feature.txt", Duration::from_secs(5)));
    assert!(
        !session
            .terminal
            .screen()
            .contents()
            .contains("base-only.txt")
    );
    session.send(b"\t");
    assert!(session.wait_for_screen("target exclusive commit", Duration::from_secs(5)));
    session.send(b"\t");
    assert!(session.wait_for_screen("base exclusive commit", Duration::from_secs(5)));
    session.send_slowly(b"\t\r", Duration::from_millis(70));
    assert!(
        session.wait_for_screen("+TARGET_FEATURE_CONTENT", Duration::from_secs(8)),
        "{}",
        session.output_tail()
    );
    assert!(session.wait_for_screen("+TARGET_SUPPORT_CONTENT", Duration::from_secs(5)));
    assert!(
        !session
            .terminal
            .screen()
            .contents()
            .contains("BASE_ONLY_CONTENT")
    );
    session.send(b"\x1b");
    assert!(session.wait_for_screen("BRANCH COMPARISON", Duration::from_secs(5)));
    session.send_slowly(b"j\r", Duration::from_millis(70));
    assert!(session.wait_for_screen("+TARGET_FEATURE_CONTENT", Duration::from_secs(8)));
    assert!(
        !session
            .terminal
            .screen()
            .contents()
            .contains("TARGET_SUPPORT_CONTENT")
    );
    session.send(b"\x1b");
    assert!(session.wait_for_screen("BRANCH COMPARISON", Duration::from_secs(5)));
    session.send(b"s");
    assert!(session.wait_for_screen("COMMITTED SOURCE", Duration::from_secs(5)));
    assert!(session.wait_for_screen("TARGET_FEATURE_CONTENT", Duration::from_secs(5)));
    assert!(
        !session
            .terminal
            .screen()
            .contents()
            .contains("WORKTREE_FEATURE_CONTENT")
    );
    session.send(b"\x1b");
    assert!(session.wait_for_screen("BRANCH COMPARISON", Duration::from_secs(5)));
    session.send(b"o");
    assert!(
        session.wait_for_screen("EDITOR", Duration::from_secs(5)),
        "{}",
        session.output_tail()
    );
    assert!(session.wait_for_screen("WORKTREE_FEATURE_CONTENT", Duration::from_secs(5)));
    assert_eq!(git(&["rev-parse", "HEAD"]), head);
}

#[test]
fn code_search_jumps_to_the_exact_source_line_and_keeps_results_in_real_pty() {
    if std::env::var("GLASS_E2E").ok().as_deref() != Some("1") {
        return;
    }

    let root = git_workspace_root();
    std::fs::create_dir(root.join("src")).unwrap();
    std::fs::write(
        root.join("src/fixture.rs"),
        "first line\nsecond line\n  distinct123 match\n",
    )
    .unwrap();
    std::fs::write(root.join("unrelated.txt"), "distinct456 match\n").unwrap();
    let fake_core = fake_core_binary(&root);
    let mut session = Session::start_with_core_binary(&binary(), &root, 100, 28, Some(&fake_core));
    assert!(session.wait_for("GLASS", Duration::from_secs(8)));
    session.wait_for_agent_surface();
    send_alt_digit(&mut session, b'2');
    session.send(b"\x1b[70;6u");
    assert!(
        session.wait_for_screen("FIND SOURCE", Duration::from_secs(5)),
        "{}",
        session.output_tail()
    );
    session.send(b"\x1b[114;5udistinct[0-9]+\tsrc\r");
    assert!(
        session.wait_for_screen("1 matching lines", Duration::from_secs(8)),
        "{}",
        session.output_tail()
    );
    assert!(session.wait_for_screen("src/fixture.rs:3:3", Duration::from_secs(5)));
    session.send(b"\r");
    assert!(session.wait_for_screen_without("FIND SOURCE", Duration::from_secs(5)));
    assert!(
        session.wait_for_screen("Ln 3 · Col 3", Duration::from_secs(5)),
        "{}",
        session.output_tail()
    );
    session.send(b"\x1b[70;6u");
    assert!(session.wait_for_screen("1 matching lines", Duration::from_secs(5)));
    assert!(session.wait_for_screen("distinct[0-9]+", Duration::from_secs(5)));
    drop(session);
    std::fs::remove_dir_all(root).unwrap();
}

#[test]
fn code_replace_previews_multiple_files_before_applying_in_real_pty() {
    if std::env::var("GLASS_E2E").ok().as_deref() != Some("1") {
        return;
    }
    let root = git_workspace_root();
    let _cleanup = TemporaryProjectGuard(root.clone());
    std::fs::write(root.join("a-first.txt"), "old_marker stays here\n").unwrap();
    std::fs::write(root.join("b-second.txt"), "old_marker twice old_marker\n").unwrap();
    let fake_core = fake_core_binary(&root);
    let mut session = Session::start_with_core_binary(&binary(), &root, 100, 28, Some(&fake_core));
    assert!(session.wait_for("GLASS", Duration::from_secs(8)));
    session.wait_for_agent_surface();
    send_alt_digit(&mut session, b'2');
    session.send(b"\x1b[70;6u");
    assert!(session.wait_for_screen("FIND SOURCE", Duration::from_secs(8)));
    session.send_slowly(b"old_marker\x14new_value\r", Duration::from_millis(35));
    assert!(
        session.wait_for_screen("REPLACE PREVIEW", Duration::from_secs(8)),
        "{}",
        session.output_tail()
    );
    assert!(
        session.wait_for_screen("+new_value stays here", Duration::from_secs(5)),
        "{}",
        session.output_tail()
    );
    session.send(b"\x1b[C");
    assert!(
        session.wait_for_screen("+new_value twice new_value", Duration::from_secs(5)),
        "{}",
        session.output_tail()
    );
    assert_eq!(
        std::fs::read_to_string(root.join("a-first.txt")).unwrap(),
        "old_marker stays here\n"
    );
    session.send(b"a");
    assert!(
        session.wait_for_screen("Replaced in 2 editor buffers", Duration::from_secs(8)),
        "{}",
        session.output_tail()
    );
    assert_eq!(
        std::fs::read_to_string(root.join("b-second.txt")).unwrap(),
        "old_marker twice old_marker\n"
    );
    session.send_slowly(b":open a-first.txt\r", Duration::from_millis(35));
    assert!(
        session.wait_for_screen("new_value stays here", Duration::from_secs(8)),
        "{}",
        session.output_tail()
    );
}

#[test]
fn problems_reviews_multi_file_quick_fixes_with_unsaved_buffers_in_real_pty() {
    if std::env::var("GLASS_E2E").ok().as_deref() != Some("1") {
        return;
    }
    fn command(session: &mut Session, input: &str, tool: &str, confirm: bool) {
        let offset = session.buffer.len();
        session.send_slowly(format!(":{input}\r").as_bytes(), Duration::from_millis(15));
        if confirm {
            assert!(
                session.wait_for_output_after(
                    offset,
                    "one-use confirmation required",
                    Duration::from_secs(8)
                ),
                "{input}: {}",
                session.output_tail()
            );
            session.send(b"y");
        }
        assert!(
            session.wait_for_screen(&format!("Completed {tool}"), Duration::from_secs(10)),
            "{input}: {}",
            session.output_tail()
        );
        session.send(b"\x1b");
    }
    fn choose_file(session: &mut Session, name: &str) {
        session.send(b"\x10");
        assert!(
            session.wait_for_screen("OPEN FILE", Duration::from_secs(5)),
            "picker for {name}: {}",
            session.output_tail()
        );
        session.send(format!("\x1b[200~{name}\x1b[201~\r").as_bytes());
        assert!(
            session.wait_for_screen_without("OPEN FILE", Duration::from_secs(8)),
            "{}",
            session.output_tail()
        );
    }
    for width in [130, 80] {
        let root = workspace_root();
        let _cleanup = TemporaryProjectGuard(root.clone());
        std::fs::create_dir(root.join("src")).unwrap();
        let source = root.join("src/main.rs");
        let helper = root.join("src/helper.rs");
        let original = "fn main() { let wrong = 1; }\n";
        let helper_original = "pub const wrong: i32 = 1;\n";
        std::fs::write(&source, original).unwrap();
        std::fs::write(&helper, helper_original).unwrap();
        let adapter = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("tests/fixtures/fake_lsp_workspace_edit.py");
        let fake_core = fake_core_binary(&root);
        let mut session =
            Session::start_with_core_binary(&binary(), &root, width, 34, Some(&fake_core));
        session.wait_for_agent_surface();
        send_alt_digit(&mut session, b'2');
        assert!(session.wait_for_screen("FILES", Duration::from_secs(8)));
        command(
            &mut session,
            &format!(
                "lsp start fixture python3 {} --workspace-quick-fix",
                adapter.display()
            ),
            "glass.lsp.start",
            true,
        );
        command(
            &mut session,
            "lsp hover fixture src/helper.rs 1 1",
            "glass.lsp.hover",
            false,
        );
        command(
            &mut session,
            "lsp diagnostics fixture src/main.rs",
            "glass.lsp.diagnostics",
            false,
        );
        choose_file(&mut session, "src/helper.rs");
        assert!(
            session.wait_for_screen("pub const wrong", Duration::from_secs(8)),
            "{}",
            session.output_tail()
        );
        // The picker keeps the existing edit/navigation mode. Enter the editor
        // explicitly when this was opened from Code navigation.
        if !session.terminal.screen().contents().contains("EDITOR") {
            session.send(b"i");
        }
        assert!(session.wait_for_screen("EDITOR", Duration::from_secs(8)));
        session.send(b"\x1b");
        session.send(b"i");
        session.send(b"\x1b[200~// unsaved helper\n\x1b[201~");
        assert!(
            session.wait_for_screen("// unsaved helper", Duration::from_secs(5)),
            "{}",
            session.output_tail()
        );
        session.send(b"\x1b");
        session.send(b"\x1b[77;6u");
        assert!(
            session.wait_for_screen("rename wrong binding", Duration::from_secs(8)),
            "{}",
            session.output_tail()
        );
        session.send(b"a");
        assert!(
            session.wait_for_screen("Rename related bindings", Duration::from_secs(8)),
            "{}",
            session.output_tail()
        );
        assert!(
            !session
                .terminal
                .screen()
                .contents()
                .contains("Stale document edit")
        );
        assert!(
            !session
                .terminal
                .screen()
                .contents()
                .contains("Unsupported command")
        );
        session.send(b"\r");
        assert!(
            session.wait_for_screen("QUICK FIX PREVIEW", Duration::from_secs(8)),
            "{}",
            session.output_tail()
        );
        assert!(session.wait_for_screen("1/2", Duration::from_secs(5)));
        assert!(session.wait_for_screen("let right = 1", Duration::from_secs(5)));
        session.send(b"\x1b[C");
        assert!(session.wait_for_screen("2/2", Duration::from_secs(5)));
        assert!(session.wait_for_screen("pub const right", Duration::from_secs(5)));
        capture_pty_frame("workspace-quick-fix", width, 34, &session.buffer);
        session.send(b"\x1b");
        assert!(session.wait_for_screen("QUICK FIXES", Duration::from_secs(5)));
        assert_eq!(std::fs::read_to_string(&source).unwrap(), original);
        assert_eq!(std::fs::read_to_string(&helper).unwrap(), helper_original);
        session.send(b"\r");
        assert!(session.wait_for_screen("QUICK FIX PREVIEW", Duration::from_secs(5)));
        session.send(b"a");
        assert!(
            session.wait_for_screen("Applied quick fix in 2", Duration::from_secs(8)),
            "{}",
            session.output_tail()
        );
        assert!(session.wait_for_screen("let right = 1", Duration::from_secs(5)));
        assert_eq!(std::fs::read_to_string(&source).unwrap(), original);
        assert_eq!(std::fs::read_to_string(&helper).unwrap(), helper_original);
        session.send(b"\x13");
        let deadline = Instant::now() + Duration::from_secs(5);
        while std::fs::read_to_string(&source).unwrap() == original && Instant::now() < deadline {
            session.settle(Duration::from_millis(100));
        }
        assert_eq!(
            std::fs::read_to_string(&source).unwrap(),
            original.replace("wrong", "right"),
            "{}",
            session.output_tail()
        );
        session.send(b"\x1b");
        assert!(session.wait_for_screen_without("EDITOR", Duration::from_secs(5)));
        choose_file(&mut session, "src/helper.rs");
        assert!(
            session.wait_for_screen("pub const right", Duration::from_secs(8)),
            "{}",
            session.output_tail()
        );
        assert!(session.wait_for_screen("// unsaved helper", Duration::from_secs(5)));
        if !session.terminal.screen().contents().contains("EDITOR") {
            session.send(b"i");
        }
        assert!(session.wait_for_screen("EDITOR", Duration::from_secs(5)));
        session.send(b"\x13");
        let expected = format!(
            "// unsaved helper\n{}",
            helper_original.replace("wrong", "right")
        );
        let deadline = Instant::now() + Duration::from_secs(5);
        while std::fs::read_to_string(&helper).unwrap() != expected && Instant::now() < deadline {
            session.settle(Duration::from_millis(100));
        }
        assert_eq!(
            std::fs::read_to_string(&helper).unwrap(),
            expected,
            "{}",
            session.output_tail()
        );
    }
}

#[test]
fn problems_previews_and_accepts_a_language_server_quick_fix_in_real_pty() {
    if std::env::var("GLASS_E2E").ok().as_deref() != Some("1") {
        return;
    }
    let root = workspace_root();
    let _cleanup = TemporaryProjectGuard(root.clone());
    std::fs::create_dir(root.join("src")).unwrap();
    let source = root.join("src/main.rs");
    let original = "fn main() { let wrong = 1; }\n";
    std::fs::write(&source, original).unwrap();
    let adapter = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures/fake_lsp_workspace_edit.py");
    let fake_core = fake_core_binary(&root);
    let mut session = Session::start_with_core_binary(&binary(), &root, 100, 28, Some(&fake_core));
    assert!(session.wait_for("GLASS", Duration::from_secs(8)));
    session.wait_for_agent_surface();
    send_alt_digit(&mut session, b'2');
    assert!(session.wait_for_screen("FILES", Duration::from_secs(8)));
    session.send_slowly(
        format!(
            ":lsp start fixture python3 {} --quick-fix\r",
            adapter.display()
        )
        .as_bytes(),
        Duration::from_millis(15),
    );
    assert!(
        session.wait_for("one-use confirmation required", Duration::from_secs(8)),
        "{}",
        session.output_tail()
    );
    let offset = session.buffer.len();
    session.send(b"y");
    assert!(
        session.wait_for_output_after(offset, "Completed glass.lsp.start", Duration::from_secs(8)),
        "{}",
        session.output_tail()
    );
    session.send_slowly(
        b":lsp diagnostics fixture src/main.rs\r",
        Duration::from_millis(20),
    );
    assert!(
        session.wait_for_screen("Completed glass.lsp.diagnostics", Duration::from_secs(10)),
        "{}",
        session.output_tail()
    );
    session.send(b"\x1b[77;6u");
    assert!(
        session.wait_for_screen("rename wrong binding", Duration::from_secs(8)),
        "{}",
        session.output_tail()
    );
    session.send(b"a");
    assert!(
        session.wait_for_screen("Rename binding to right", Duration::from_secs(8)),
        "{}",
        session.output_tail()
    );
    assert!(
        !session
            .terminal
            .screen()
            .contents()
            .contains("Unsupported command")
    );
    session.send(b"\r");
    assert!(
        session.wait_for_screen("Enter accept", Duration::from_secs(8)),
        "{}",
        session.output_tail()
    );
    assert_eq!(std::fs::read_to_string(&source).unwrap(), original);
    session.send(b"\r");
    assert!(
        session.wait_for_screen("let right = 1", Duration::from_secs(8)),
        "{}",
        session.output_tail()
    );
    assert_eq!(std::fs::read_to_string(&source).unwrap(), original);
    session.send(b"\x13");
    let deadline = Instant::now() + Duration::from_secs(5);
    while std::fs::read_to_string(&source).unwrap() == original && Instant::now() < deadline {
        session.settle(Duration::from_millis(100));
    }
    assert_eq!(
        std::fs::read_to_string(&source).unwrap(),
        "fn main() { let right = 1; }\n"
    );
}

#[test]
fn project_message_search_jumps_to_a_saved_thread_in_real_pty() {
    if std::env::var("GLASS_E2E").ok().as_deref() != Some("1") {
        return;
    }

    let root = git_workspace_root();
    seed_project_threads(&root);
    let registry_path = root.join(".glass/threads/registry.json");
    let mut registry: serde_json::Value =
        serde_json::from_slice(&std::fs::read(&registry_path).unwrap()).unwrap();
    let sessions = root.join(".glass/agent-sessions");
    std::fs::create_dir_all(&sessions).unwrap();
    let path = sessions.join("search-fixture.jsonl");
    std::fs::write(
        &path,
        concat!(
            "{\"k\":\"reasoning\",\"t\":\"distinctive private note\"}\n",
            "{\"k\":\"assistant\",\"t\":\"a distinctive project message\"}\n",
        ),
    )
    .unwrap();
    let run = &mut registry["threads"][1]["runs"][0];
    run["coreSessionId"] = serde_json::json!("search-fixture");
    run["coreSessionPath"] = serde_json::json!(path);
    std::fs::write(&registry_path, serde_json::to_vec(&registry).unwrap()).unwrap();

    let fake_core = fake_core_binary(&root);
    let mut session = Session::start_with_core_binary(&binary(), &root, 100, 28, Some(&fake_core));
    assert!(session.wait_for("GLASS", Duration::from_secs(8)));
    session.wait_for_agent_surface();
    session.send(b"\x1b[102;7u");
    assert!(session.wait_for_screen("FIND PROJECT MESSAGES", Duration::from_secs(5)));
    session.send(b"distinctive");
    assert!(
        session.wait_for_screen("1/1 matches", Duration::from_secs(5)),
        "{}",
        session.terminal.screen().contents()
    );
    assert!(
        session
            .terminal
            .screen()
            .contents()
            .contains("Second thread")
    );
    session.send(b"\r");
    assert!(session.wait_for_screen_without("FIND PROJECT MESSAGES", Duration::from_secs(5)));
    assert!(session.wait_for_screen("a distinctive project message", Duration::from_secs(5)));
    session.send(b"\x1b[102;7u");
    assert!(session.wait_for_screen("1/1 matches", Duration::from_secs(5)));
    assert!(session.terminal.screen().contents().contains("distinctive"));
    drop(session);
    std::fs::remove_dir_all(root).unwrap();
}

#[test]
fn project_thread_picker_is_discoverable_at_desktop_and_compact_sizes() {
    if std::env::var("GLASS_E2E").ok().as_deref() != Some("1") {
        return;
    }

    for (cols, rows) in [(80, 24), (50, 16)] {
        let root = git_workspace_root();
        seed_project_threads(&root);
        let fake_core = fake_core_binary(&root);
        let mut session =
            Session::start_with_core_binary(&binary(), &root, cols, rows, Some(&fake_core));
        assert!(session.wait_for("GLASS", Duration::from_secs(8)));
        if cols <= 50 {
            session.wait_for_agent_surface_with_probe("trusted project");
        } else {
            session.wait_for_agent_surface();
        }

        send_ctrl_shift_t(&mut session);
        assert!(
            session.wait_for_visible("PROJECT THREADS", Duration::from_secs(5)),
            "thread picker did not open at {cols}x{rows}\n{}",
            session.output_tail()
        );
        assert!(
            session.wait_for_visible("First thread · completed", Duration::from_secs(5)),
            "readable thread title/status missing at {cols}x{rows}\n{}",
            session.output_tail()
        );
        assert!(
            session.wait_for_visible("Second thread · completed", Duration::from_secs(5)),
            "second thread missing at {cols}x{rows}\n{}",
            session.output_tail()
        );
        session.send(b"/missing\r");
        assert!(
            session.wait_for_screen("No matching conversations", Duration::from_secs(5)),
            "no-match Enter closed or bypassed the filter at {cols}x{rows}\n{}",
            session.output_tail()
        );
        session.send(b"\x1b");
        assert!(
            session.wait_for_screen("3 conversations · / filter", Duration::from_secs(5)),
            "Escape did not clear the filter at {cols}x{rows}\n{}",
            session.output_tail()
        );
        session.send(b"\x1b[200~second\nCOMPLETED\x1b[201~");
        assert!(
            session.wait_for_screen("Filter 1/3", Duration::from_secs(5)),
            "pasted filter did not narrow the list at {cols}x{rows}\n{}",
            session.output_tail()
        );
        session.clear_output();
        session.send(b"\r");
        let close_deadline = Instant::now() + Duration::from_secs(5);
        while session
            .terminal
            .screen()
            .contents()
            .contains("PROJECT THREADS")
            && Instant::now() < close_deadline
        {
            session.settle(Duration::from_millis(100));
        }
        assert!(
            session.wait_for_screen("Second thread · completed", Duration::from_secs(5)),
            "Enter did not select the highlighted thread at {cols}x{rows}\n{}",
            session.output_tail()
        );
        assert!(
            !session
                .terminal
                .screen()
                .contents()
                .contains("PROJECT THREADS"),
            "Enter left the thread picker open at {cols}x{rows}\n{}",
            session.output_tail()
        );
        assert!(
            !session.visible_output().contains("Sending"),
            "thread selection dispatched a prompt at {cols}x{rows}\n{}",
            session.output_tail()
        );
        session.send(b"\x1b");
        session.settle(Duration::from_millis(200));
        session.kill();
        let _ = std::fs::remove_file(fake_core);
        let _ = std::fs::remove_dir_all(root);
    }
}

#[test]
fn live_core_response_crash_reopens_as_uncertain_without_replay() {
    if std::env::var("GLASS_E2E").ok().as_deref() != Some("1") {
        return;
    }
    let root = git_workspace_root();
    let fixture_state = root.join(".glass");
    std::fs::create_dir_all(&fixture_state).unwrap();
    std::fs::write(fixture_state.join("e2e-core-request-log"), "enabled").unwrap();
    std::fs::write(fixture_state.join("e2e-core-recovery-gate"), "enabled").unwrap();
    let mut fixture_child = FixtureChildGuard::new(fixture_state.join("e2e-core-recovery-pid"));
    let fake_core = fake_core_binary(&root);
    let prompt = "live-response-crash-window";
    let mut session = Session::start_with_core_binary(&binary(), &root, 80, 24, Some(&fake_core));
    assert!(session.wait_for("GLASS", Duration::from_secs(8)));
    session.wait_for_agent_surface();

    start_core_conversation(&mut session, "crash-owner", "recovery check");
    assert!(
        session.wait_for_screen("Spawned agent-0002", Duration::from_secs(5)),
        "resident agent did not spawn\n{}",
        session.output_tail()
    );
    send_ctrl_shift_t(&mut session);
    assert!(session.wait_for("PROJECT THREADS", Duration::from_secs(5)));
    assert!(session.wait_for("crash-owner", Duration::from_secs(5)));
    session.send(b"\r\r");
    assert!(session.wait_for_screen("CORE  ", Duration::from_secs(5)));
    session.send(prompt.as_bytes());
    session.send(b"\r");

    let started = fixture_state.join("e2e-core-recovery-started");
    let deadline = Instant::now() + Duration::from_secs(12);
    while !started.exists() && Instant::now() < deadline {
        session.settle(Duration::from_millis(50));
    }
    assert!(
        started.exists(),
        "fake Core did not enter the live response window\n{}",
        session.output_tail()
    );
    let registry_path = fixture_state.join("threads/registry.json");
    let deadline = Instant::now() + Duration::from_secs(8);
    let working_registry = loop {
        let registry: serde_json::Value =
            serde_json::from_slice(&std::fs::read(&registry_path).unwrap()).unwrap();
        if registry["threads"][0]["sendAttempts"][0]["status"] == "working"
            || Instant::now() >= deadline
        {
            break registry;
        }
        session.settle(Duration::from_millis(50));
    };
    assert_eq!(
        working_registry["threads"][0]["sendAttempts"][0]["status"], "working",
        "the interruption must happen after Glass persisted an active delivery"
    );
    assert!(
        fixture_state.join("e2e-core-recovery-pid").exists(),
        "fixture recorded its exact child pid"
    );

    // Kill the Glass UI first, leaving the runtime blocked before its response;
    // then stop only this test's fake Core child so it cannot outlive the case.
    session.kill();
    fixture_child.terminate();

    let mut reopened = Session::start_with_core_binary(&binary(), &root, 80, 24, Some(&fake_core));
    assert!(reopened.wait_for("GLASS", Duration::from_secs(8)));
    reopened.wait_for_agent_surface();

    send_ctrl_shift_a(&mut reopened);
    assert!(reopened.wait_for("ATTENTION INBOX", Duration::from_secs(5)));
    assert!(
        reopened.wait_for("Message delivery uncertain", Duration::from_secs(8)),
        "the interrupted live send was not classified for inspection\n{}",
        reopened.output_tail()
    );
    reopened.send(b"\r");
    assert!(
        reopened.wait_for("Message delivery uncertain", Duration::from_secs(5)),
        "attention item did not open its owning conversation\n{}",
        reopened.output_tail()
    );

    let registry: serde_json::Value =
        serde_json::from_slice(&std::fs::read(&registry_path).unwrap()).unwrap();
    let attempts = registry["threads"][0]["sendAttempts"].as_array().unwrap();
    assert_eq!(attempts.len(), 1);
    assert_eq!(attempts[0]["status"], "uncertain");
    assert!(
        attempts[0]["text"]
            .as_str()
            .is_some_and(|text| text.contains(prompt)),
        "uncertain attempt lost the user prompt: {registry}"
    );
    let requests = std::fs::read_to_string(fixture_state.join("e2e-core-requests.jsonl"))
        .expect("fake Core request log is present");
    assert_eq!(
        requests
            .lines()
            .filter(|line| {
                serde_json::from_str::<serde_json::Value>(line)
                    .ok()
                    .is_some_and(|request| request["method"] == "turn/prompt")
            })
            .count(),
        1,
        "reopening must not replay the interrupted request"
    );
    reopened.kill();
    let _ = std::fs::remove_file(fake_core);
    let _ = std::fs::remove_dir_all(root);
}

#[test]
fn uncertain_send_opens_attention_without_replaying_after_restart() {
    if std::env::var("GLASS_E2E").ok().as_deref() != Some("1") {
        return;
    }

    let prompt = "inspect marker";
    for (cols, rows) in [(80, 24), (50, 16)] {
        let root = git_workspace_root();
        let data_home = root.join(".glass/xdg-data");
        let fixture_state = root.join(".glass");
        std::fs::create_dir_all(&fixture_state).unwrap();
        std::fs::write(fixture_state.join("e2e-core-request-log"), "enabled").unwrap();
        seed_uncertain_send_attempt(&root, prompt);
        let fake_core = fake_core_binary(&root);
        let mut session = Session::start_with_data_home_options(
            &binary(),
            &root,
            cols,
            rows,
            Some(&fake_core),
            Some(&data_home),
        );
        assert!(session.wait_for("GLASS", Duration::from_secs(8)));
        if cols <= 50 {
            session.wait_for_agent_surface_with_probe("trusted project");
        } else {
            session.wait_for_agent_surface();
        }

        send_ctrl_shift_a(&mut session);
        assert!(
            session.wait_for("ATTENTION INBOX", Duration::from_secs(5)),
            "reopened unresolved attempt was not reachable from the attention inbox at {cols}x{rows}\n{}",
            session.output_tail()
        );
        assert!(
            session.wait_for("Message delivery uncertain", Duration::from_secs(8)),
            "uncertain delivery was not shown after restart at {cols}x{rows}\n{}",
            session.output_tail()
        );
        assert!(
            session.wait_for(prompt, Duration::from_secs(5)),
            "attention item omitted the message needed for inspection at {cols}x{rows}\n{}",
            session.output_tail()
        );
        session.send(b"\r");
        assert!(
            session.wait_for("Message delivery uncertain", Duration::from_secs(5)),
            "activating the attention item did not select its owning conversation at {cols}x{rows}\n{}",
            session.output_tail()
        );

        let registry: serde_json::Value = serde_json::from_slice(
            &std::fs::read(fixture_state.join("threads/registry.json")).unwrap(),
        )
        .unwrap();
        let attempts = registry["threads"][0]["sendAttempts"].as_array().unwrap();
        assert_eq!(attempts.len(), 1);
        assert_eq!(
            attempts[0]["attemptId"],
            "attempt-00000000000000000000000000000001"
        );
        assert_eq!(attempts[0]["clientMessageId"], "client-e2e-uncertain");
        assert_eq!(attempts[0]["text"], prompt);
        assert_eq!(attempts[0]["status"], "uncertain");

        let log = std::fs::read_to_string(fixture_state.join("e2e-core-requests.jsonl"))
            .expect("fake Core request log is present");
        let requests = log
            .lines()
            .map(|line| serde_json::from_str::<serde_json::Value>(line).unwrap())
            .collect::<Vec<_>>();
        assert_eq!(
            requests
                .iter()
                .filter(|request| request["method"] == "turn/prompt")
                .count(),
            0,
            "opening an uncertain attempt must never replay the prompt"
        );
        session.kill();
        let _ = std::fs::remove_file(fake_core);
        let _ = std::fs::remove_dir_all(root);
    }
}

#[test]
fn uncertain_send_retry_requires_confirmation_and_reuses_client_message_id() {
    if std::env::var("GLASS_E2E").ok().as_deref() != Some("1") {
        return;
    }
    let prompt = "inspect marker before retry";
    let root = git_workspace_root();
    let data_home = root.join(".glass/xdg-data");
    let fixture_state = root.join(".glass");
    std::fs::create_dir_all(&fixture_state).unwrap();
    std::fs::write(fixture_state.join("e2e-core-request-log"), "enabled").unwrap();
    std::fs::write(
        fixture_state.join("e2e-core-preserve-resume-session"),
        "enabled",
    )
    .unwrap();
    seed_uncertain_send_attempt(&root, prompt);
    let fake_core = fake_core_binary(&root);
    let mut session = Session::start_with_data_home_options(
        &binary(),
        &root,
        80,
        24,
        Some(&fake_core),
        Some(&data_home),
    );
    assert!(session.wait_for("GLASS", Duration::from_secs(8)));
    session.wait_for_agent_surface();

    send_ctrl_shift_a(&mut session);
    assert!(session.wait_for("ATTENTION INBOX", Duration::from_secs(5)));
    assert!(session.wait_for(prompt, Duration::from_secs(8)));
    session.send(b"\r");
    assert!(
        session.wait_for("Message delivery uncertain", Duration::from_secs(5)),
        "opening the uncertain attempt did not show its review state\n{}",
        session.output_tail()
    );

    session.send(b"\x1b");
    let mut confirming_resume = false;
    for _ in 0..3 {
        complete_glass_action(
            &mut session,
            "glass resume conversation",
            "Resume conversation",
            "agent resume",
            "",
        );
        if session.wait_for_screen("Enter/Y approve", Duration::from_secs(3)) {
            confirming_resume =
                session.wait_for_screen("glass.agent.resume", Duration::from_secs(1));
            break;
        }
        assert!(
            session
                .terminal
                .screen()
                .contents()
                .contains("workspace busy"),
            "resume failed without a transient workspace conflict\n{}",
            session.output_tail()
        );
        session.settle(Duration::from_secs(1));
    }
    assert!(
        confirming_resume,
        "resuming the exact Core session did not ask for confirmation\n{}",
        session.output_tail()
    );
    session.send(b"\r");
    let registry_path = fixture_state.join("threads/registry.json");
    let deadline = Instant::now() + Duration::from_secs(12);
    let registry = loop {
        let registry: serde_json::Value =
            serde_json::from_slice(&std::fs::read(&registry_path).unwrap()).unwrap();
        let latest_is_idle = registry["threads"][0]["runs"]
            .as_array()
            .and_then(|runs| runs.last())
            .is_some_and(|run| run["classification"] == "idle");
        if latest_is_idle || Instant::now() >= deadline {
            break registry;
        }
        session.settle(Duration::from_millis(100));
    };
    assert_eq!(
        registry["threads"][0]["runs"]
            .as_array()
            .unwrap()
            .last()
            .unwrap()["classification"],
        "idle",
        "Core session did not become ready for an explicit retry: {registry}"
    );

    // Registry persistence happens before the TUI's workspace snapshot is
    // refreshed. Let the resume transition settle before requesting retry.
    session.settle(Duration::from_millis(750));
    fn open_retry(session: &mut Session) {
        for _ in 0..3 {
            complete_glass_action(
                session,
                "glass retry failed",
                "Retry failed or uncertain message",
                "agent retry",
                "",
            );
            if session.wait_for_screen("RETRY UNCERTAIN DELIVERY", Duration::from_secs(3)) {
                return;
            }
            assert!(
                session
                    .terminal
                    .screen()
                    .contents()
                    .contains("Could not verify"),
                "retry did not show confirmation or a transient verification conflict\n{}",
                session.output_tail()
            );
            session.settle(Duration::from_secs(1));
        }
        panic!("retry confirmation did not open\n{}", session.output_tail());
    }
    open_retry(&mut session);
    assert!(session.wait_for("same client message ID", Duration::from_secs(5)));
    session.send(b"\x1b");
    assert!(session.wait_for_screen_without("RETRY UNCERTAIN DELIVERY", Duration::from_secs(5)));
    let requests_path = fixture_state.join("e2e-core-requests.jsonl");
    let requests = std::fs::read_to_string(&requests_path).unwrap();
    assert_eq!(requests.matches("\"method\":\"turn/prompt\"").count(), 0);
    let before_retry: serde_json::Value =
        serde_json::from_slice(&std::fs::read(&registry_path).unwrap()).unwrap();
    assert_eq!(
        before_retry["threads"][0]["sendAttempts"]
            .as_array()
            .unwrap()
            .len(),
        1
    );

    open_retry(&mut session);
    session.send(b"\r");
    let deadline = Instant::now() + Duration::from_secs(8);
    let after_retry = loop {
        let registry: serde_json::Value =
            serde_json::from_slice(&std::fs::read(&registry_path).unwrap()).unwrap();
        let attempts = registry["threads"][0]["sendAttempts"].as_array().unwrap();
        if attempts.len() == 2 && attempts[1]["status"] == "settled" || Instant::now() >= deadline {
            break registry;
        }
        session.settle(Duration::from_millis(100));
    };
    let attempts = after_retry["threads"][0]["sendAttempts"]
        .as_array()
        .unwrap();
    assert_eq!(
        attempts.len(),
        2,
        "retry creates a distinct delivery record"
    );
    assert_eq!(attempts[0]["status"], "uncertain");
    assert_eq!(attempts[1]["status"], "settled");
    assert_eq!(
        attempts[0]["clientMessageId"],
        attempts[1]["clientMessageId"]
    );
    assert_ne!(attempts[0]["attemptId"], attempts[1]["attemptId"]);
    assert_eq!(attempts[1]["text"], prompt);
    assert!(
        attempts[1]["engineRequestId"]
            .as_str()
            .is_some_and(|id| !id.is_empty())
    );
    let requests = std::fs::read_to_string(requests_path).unwrap();
    assert_eq!(requests.matches("\"method\":\"turn/prompt\"").count(), 1);
    assert!(
        requests.contains(prompt),
        "Core did not receive the saved retry text"
    );
    session.kill();
    let _ = std::fs::remove_file(fake_core);
    let _ = std::fs::remove_dir_all(root);
}

#[test]
fn failed_core_turn_is_reviewable_and_retry_requires_confirmation() {
    if std::env::var("GLASS_E2E").ok().as_deref() != Some("1") {
        return;
    }
    let prompt = "review the failed Core turn before retry";
    let root = git_workspace_root();
    let data_home = root.join(".glass/xdg-data");
    let fixture_state = root.join(".glass");
    std::fs::create_dir_all(&fixture_state).unwrap();
    std::fs::write(fixture_state.join("e2e-core-request-log"), "enabled").unwrap();
    std::fs::write(
        fixture_state.join("e2e-core-preserve-resume-session"),
        "enabled",
    )
    .unwrap();
    seed_failed_send_attempt(&root, prompt);
    let fake_core = fake_core_binary(&root);
    let mut session = Session::start_with_data_home_options(
        &binary(),
        &root,
        80,
        24,
        Some(&fake_core),
        Some(&data_home),
    );
    assert!(session.wait_for("GLASS", Duration::from_secs(8)));
    session.wait_for_agent_surface();

    send_ctrl_shift_a(&mut session);
    assert!(session.wait_for("ATTENTION INBOX", Duration::from_secs(5)));
    assert!(session.wait_for("Core turn failed", Duration::from_secs(5)));
    session.send(b"\r");
    assert!(session.wait_for("Core turn failed · inspect it", Duration::from_secs(5)));
    let registry_path = fixture_state.join("threads/registry.json");
    let selected: serde_json::Value =
        serde_json::from_slice(&std::fs::read(&registry_path).unwrap()).unwrap();
    assert_eq!(
        selected["threads"][0]["sendAttempts"][0]["status"],
        "failed"
    );
    let requests_path = fixture_state.join("e2e-core-requests.jsonl");
    let requests = std::fs::read_to_string(&requests_path).unwrap();
    assert_eq!(requests.matches("\"method\":\"turn/prompt\"").count(), 0);

    session.send(b"\x1b[27u");
    session.send(b"\x0b");
    session.send_slowly(b"agent resume\r", Duration::from_millis(20));
    assert!(session.wait_for_screen("REVIEW MUTATION", Duration::from_secs(5)));
    session.send(b"\r");
    let resume_deadline = Instant::now() + Duration::from_secs(12);
    loop {
        let registry: serde_json::Value =
            serde_json::from_slice(&std::fs::read(&registry_path).unwrap()).unwrap();
        let resumed = registry["threads"][0]["runs"]
            .as_array()
            .is_some_and(|runs| {
                runs.len() > 1
                    && runs
                        .last()
                        .is_some_and(|run| run["classification"] == "idle")
            });
        if resumed || Instant::now() >= resume_deadline {
            assert!(resumed, "Core session did not resume as idle: {registry}");
            break;
        }
        session.settle(Duration::from_millis(100));
    }
    // The registry is persisted before the TUI workspace snapshot has finished
    // observing the resumed Core run.
    session.settle(Duration::from_millis(750));
    open_send_retry_review(&mut session, "RETRY FAILED CORE TURN");
    assert!(
        session.wait_for("RETRY FAILED CORE TURN", Duration::from_secs(5)),
        "failed Core response did not require an explicit retry confirmation\n{}",
        session.output_tail()
    );
    session.send(b"\x1b");
    let after_cancel: serde_json::Value =
        serde_json::from_slice(&std::fs::read(&registry_path).unwrap()).unwrap();
    assert_eq!(
        after_cancel["threads"][0]["sendAttempts"][0]["status"], "failed",
        "cancelling the retry confirmation preserves the failed attempt"
    );
    let requests = std::fs::read_to_string(&requests_path).unwrap();
    assert_eq!(requests.matches("\"method\":\"turn/prompt\"").count(), 0);
    open_send_retry_review(&mut session, "RETRY FAILED CORE TURN");
    assert!(session.wait_for("RETRY FAILED CORE TURN", Duration::from_secs(5)));
    session.send(b"\r");
    let retry_deadline = Instant::now() + Duration::from_secs(8);
    let after_retry = loop {
        let registry: serde_json::Value =
            serde_json::from_slice(&std::fs::read(&registry_path).unwrap()).unwrap();
        let attempts = registry["threads"][0]["sendAttempts"].as_array().unwrap();
        if (attempts.len() == 2 && attempts[1]["status"] == "settled")
            || Instant::now() >= retry_deadline
        {
            break registry;
        }
        session.settle(Duration::from_millis(100));
    };
    let attempts = after_retry["threads"][0]["sendAttempts"]
        .as_array()
        .unwrap();
    assert_eq!(
        attempts.len(),
        2,
        "retry creates a new attempt; requests={}\n{}",
        std::fs::read_to_string(&requests_path).unwrap(),
        session.output_tail()
    );
    assert_eq!(attempts[0]["status"], "failed");
    assert_eq!(attempts[1]["status"], "settled");
    assert_eq!(
        attempts[0]["clientMessageId"],
        attempts[1]["clientMessageId"]
    );
    assert_ne!(attempts[0]["attemptId"], attempts[1]["attemptId"]);
    let requests = std::fs::read_to_string(requests_path).unwrap();
    assert_eq!(requests.matches("\"method\":\"turn/prompt\"").count(), 1);
    session.kill();
    let _ = std::fs::remove_file(fake_core);
    let _ = std::fs::remove_dir_all(root);
}

#[test]
fn failed_core_response_is_visible_and_can_be_retried_explicitly() {
    if std::env::var("GLASS_E2E").ok().as_deref() != Some("1") {
        return;
    }
    let root = workspace_root();
    let data_home = root.join(".glass/xdg-data");
    let fixture_state = root.join(".glass");
    std::fs::create_dir_all(&fixture_state).unwrap();
    std::fs::write(fixture_state.join("e2e-core-request-log"), "enabled").unwrap();
    let fake_core = fake_core_binary_with_mode("prompt-error");
    let mut session = Session::start_with_data_home_options(
        &binary(),
        &root,
        100,
        30,
        Some(&fake_core),
        Some(&data_home),
    );
    assert!(session.wait_for("GLASS", Duration::from_secs(8)));
    session.wait_for_agent_surface();

    start_core_conversation(&mut session, "assistant", "report a safe test failure");
    assert!(session.wait_for_screen("Spawned agent-0002", Duration::from_secs(8)));
    send_ctrl_shift_t(&mut session);
    assert!(session.wait_for("PROJECT THREADS", Duration::from_secs(5)));
    assert!(session.wait_for_screen("2 conversations", Duration::from_secs(8)));
    assert!(session.wait_for("idle", Duration::from_secs(8)));
    session.send(b"\r");
    assert!(session.wait_for_screen("CORE  ", Duration::from_secs(5)));
    session.clear_output();
    session.send(b"\r");
    assert!(session.wait_for("▌", Duration::from_secs(5)));
    let prompt = "inspect the failed response without exposing its raw message";
    session.send_slowly(prompt.as_bytes(), Duration::from_millis(2));
    assert!(session.wait_for_composer_text(prompt, Duration::from_secs(5)));
    session.send(b"\r");
    assert!(
        session.wait_for("ERROR", Duration::from_secs(8))
            && session.wait_for("Your message is saved", Duration::from_secs(2)),
        "correlated Core error was not projected into the active conversation\n{}",
        session.output_tail()
    );
    let failed_turn_frame = session.visible_output();
    assert!(
        session.terminal.screen().contents().contains("CORE  Idle"),
        "failed Core turn did not report its idle lifecycle\n{failed_turn_frame}"
    );
    assert!(
        !failed_turn_frame.contains("response received"),
        "idle after a failed Core prompt was incorrectly presented as a successful response"
    );
    assert!(!session.visible_output().contains("fixture provider detail"));

    let registry_path = fixture_state.join("threads/registry.json");
    let registry: serde_json::Value =
        serde_json::from_slice(&std::fs::read(&registry_path).unwrap()).unwrap();
    let thread = registry["threads"]
        .as_array()
        .unwrap()
        .iter()
        .find(|thread| {
            thread["sendAttempts"]
                .as_array()
                .is_some_and(|attempts| attempts.iter().any(|attempt| attempt["text"] == prompt))
        })
        .expect("the failed prompt must belong to one conversation");
    let attempts = thread["sendAttempts"].as_array().unwrap();
    assert_eq!(attempts.last().unwrap()["status"], "failed");
    assert!(attempts.last().unwrap()["engineRequestId"].is_string());
    assert_eq!(
        thread["runs"].as_array().unwrap().last().unwrap()["classification"],
        "idle"
    );

    send_ctrl_shift_a(&mut session);
    assert!(session.wait_for("ATTENTION INBOX", Duration::from_secs(5)));
    assert!(session.wait_for("Core turn failed", Duration::from_secs(5)));
    session.send(b"\r");
    assert!(session.wait_for("Core turn failed · inspect it", Duration::from_secs(5)));
    session.send(b"\x1b");
    open_send_retry_review(&mut session, "RETRY FAILED CORE TURN");
    assert!(
        session.wait_for("RETRY FAILED CORE TURN", Duration::from_secs(5)),
        "failed Core attempt did not open its retry confirmation\n{}",
        session.output_tail()
    );
    session.send(b"\x1b");
    let requests = std::fs::read_to_string(fixture_state.join("e2e-core-requests.jsonl"))
        .expect("fake Core request log is present");
    assert_eq!(requests.matches("\"method\":\"turn/prompt\"").count(), 1);
    session.kill();
    let _ = std::fs::remove_file(fake_core);
    let _ = std::fs::remove_dir_all(root);
}

#[test]
fn resident_core_stderr_does_not_corrupt_the_tui_screen() {
    if std::env::var("GLASS_E2E").ok().as_deref() != Some("1") {
        return;
    }
    let root = workspace_root();
    let data_home = root.join(".glass/xdg-data");
    let fake_core = fake_core_binary_with_mode("stderr-probe");
    let mut session = Session::start_with_data_home_options(
        &binary(),
        &root,
        100,
        30,
        Some(&fake_core),
        Some(&data_home),
    );
    assert!(
        session.wait_for("GLASS", Duration::from_secs(8)),
        "TUI did not start\n{}",
        session.output_tail()
    );
    session.settle(Duration::from_millis(300));
    let frame = session.visible_output();
    assert!(
        !frame.contains("GLASS_CORE_STDERR_PROBE"),
        "resident Core stderr was written over the alternate screen\n{frame}"
    );
    session.kill();
    let _ = std::fs::remove_file(fake_core);
    let _ = std::fs::remove_dir_all(root);
}

#[test]
fn palette_dismissal_preserves_editable_draft() {
    if std::env::var("GLASS_E2E").ok().as_deref() != Some("1") {
        return;
    }
    let root = workspace_root();
    let mut session = Session::start(&binary(), &root, 118, 32);
    session.wait_for_agent_surface();
    session.send(b"/");
    session.send_slowly(b"glass", Duration::from_millis(20));
    session.settle(Duration::from_millis(300));
    session.send(b"\x1b");
    session.send_slowly(b"-draft", Duration::from_millis(20));
    assert!(
        session.wait_for_composer_text("/glass-draft", Duration::from_secs(5)),
        "Escape did not preserve the filtered command as editable composer text\n{}",
        session.output_tail()
    );
    session.kill();
}

#[test]
fn phone_size_keeps_primary_surfaces_reachable() {
    if std::env::var("GLASS_E2E").ok().as_deref() != Some("1") {
        return;
    }
    let root = workspace_root();
    let mut session = Session::start(&binary(), &root, 48, 18);
    session.set_window(48, 18);
    assert!(
        session.wait_for("Agent", Duration::from_secs(5)),
        "phone layout must keep Agent reachable"
    );
    session.send(b"/");
    session.send(b"open code");
    assert!(
        session.wait_for_screen("Open Code", Duration::from_secs(5)),
        "phone slash menu did not expose Code navigation\n{}",
        session.output_tail()
    );
    session.send(b"\r");
    assert!(
        session.wait_for("FILES", Duration::from_secs(5)),
        "phone slash action did not open Code\n{}",
        session.output_tail()
    );
    session.kill();
}

#[test]
fn desktop_surface_tabs_render_every_workbench() {
    if std::env::var("GLASS_E2E").ok().as_deref() != Some("1") {
        return;
    }
    let root = workspace_root();
    let mut session = Session::start(&binary(), &root, 118, 32);
    assert!(
        session.wait_for("GLASS", Duration::from_secs(8)),
        "first frame never rendered"
    );
    session.wait_for_agent_surface();

    for (key, marker) in [
        (b'2', "FILES"),
        (b'3', "No page open"),
        (b'4', "TERMINAL"),
        (b'5', "GIT"),
    ] {
        send_alt_digit(&mut session, key);
        assert!(
            session.wait_for(marker, Duration::from_secs(5)),
            "{marker} missing after desktop surface key {}\n{}",
            key as char,
            session.output_tail()
        );
    }
    send_alt_digit(&mut session, b'1');
    session.send(b"agent-return-probe");
    assert!(
        session.wait_for_composer_text("agent-return-probe", Duration::from_secs(5)),
        "Alt-1 did not return to the Agent composer\n{}",
        session.output_tail()
    );
    session.kill();
}

#[test]
fn phone_surface_tabs_keep_the_compact_workbench_reachable() {
    if std::env::var("GLASS_E2E").ok().as_deref() != Some("1") {
        return;
    }
    let root = workspace_root();
    let mut session = Session::start(&binary(), &root, 48, 18);
    assert!(
        session.wait_for("GLASS", Duration::from_secs(8)),
        "first phone frame never rendered"
    );
    session.wait_for_agent_surface();

    for (key, marker) in [
        (b'2', "FILES"),
        (b'3', "No page open"),
        (b'4', "TERMINAL"),
        (b'5', "GIT"),
    ] {
        send_alt_digit(&mut session, key);
        assert!(
            session.wait_for(marker, Duration::from_secs(5)),
            "{marker} missing after phone surface key {}\n{}",
            key as char,
            session.output_tail()
        );
    }
    send_alt_digit(&mut session, b'1');
    session.send(b"agent-return-probe");
    assert!(
        session.wait_for_composer_text("agent-return-probe", Duration::from_secs(5)),
        "Alt-1 did not return to the Agent composer on a phone-sized terminal\n{}",
        session.output_tail()
    );
    session.kill();
}

#[test]
fn arrows_remain_composer_input_and_alt_switch_preserves_draft() {
    if std::env::var("GLASS_E2E").ok().as_deref() != Some("1") {
        return;
    }
    let root = workspace_root();
    let mut session = Session::start(&binary(), &root, 118, 32);
    assert!(
        session.wait_for("GLASS", Duration::from_secs(8)),
        "first frame never rendered"
    );
    session.settle(Duration::from_millis(600));
    session.wait_for_agent_surface();

    session.send(b"arrow draft");
    assert!(session.wait_for_composer_text("arrow draft", Duration::from_secs(3)));
    session.send(b"\x1b[C");
    assert!(session.wait_for_composer_text("arrow draft", Duration::from_secs(3)));
    send_alt_digit(&mut session, b'2');
    assert!(
        session.wait_for("FILES", Duration::from_secs(5)),
        "Alt-2 did not open Code\n{}",
        session.output_tail()
    );
    session.clear_output();
    send_alt_digit(&mut session, b'1');
    assert!(
        session.wait_for_screen("CORE  ", Duration::from_secs(5)),
        "Alt-1 did not return to Agent\n{}",
        session.output_tail()
    );
    assert!(
        session.wait_for_composer_text("arrow draft", Duration::from_secs(3)),
        "returning to Agent lost the draft"
    );
    session.kill();
}

#[test]
fn compact_surface_tabs_keep_primary_workbenches_reachable() {
    if std::env::var("GLASS_E2E").ok().as_deref() != Some("1") {
        return;
    }
    let root = workspace_root();
    let mut session = Session::start(&binary(), &root, 72, 24);
    assert!(
        session.wait_for("GLASS", Duration::from_secs(8)),
        "first compact frame never rendered"
    );
    session.wait_for_agent_surface();
    for (key, marker) in [
        (b'2', "FILES"),
        (b'3', "No page open"),
        (b'4', "TERMINAL"),
        (b'5', "GIT"),
    ] {
        send_alt_digit(&mut session, key);
        assert!(
            session.wait_for(marker, Duration::from_secs(5)),
            "{marker} missing after compact surface key {}\n{}",
            key as char,
            session.output_tail()
        );
    }
    send_alt_digit(&mut session, b'1');
    session.send(b"agent-return-probe");
    assert!(
        session.wait_for_composer_text("agent-return-probe", Duration::from_secs(5)),
        "Alt-1 did not return to the compact Agent composer\n{}",
        session.output_tail()
    );
    session.kill();
}

#[test]
fn launcher_routes_and_surface_actions_remain_interactive() {
    if std::env::var("GLASS_E2E").ok().as_deref() != Some("1") {
        return;
    }
    let root = workspace_root();
    let mut session = Session::start(&binary(), &root, 118, 32);
    assert!(
        session.wait_for("GLASS", Duration::from_secs(8)),
        "first frame never rendered"
    );
    session.wait_for_agent_surface();

    for (key, marker) in [
        (b'2', "FILES"),
        (b'3', "No page open"),
        (b'4', "TERMINAL"),
        (b'5', "GIT"),
    ] {
        send_alt_digit(&mut session, key);
        assert!(
            session.wait_for(marker, Duration::from_secs(5)),
            "{marker} missing before action test\n{}",
            session.output_tail()
        );
        session.send(b"a");
        assert!(
            session.wait_for("DETAILS", Duration::from_secs(5)),
            "launcher menu did not open on surface {}\n{}",
            key as char,
            session.output_tail()
        );
        session.send(b"\x1b");
        session.settle(Duration::from_millis(300));
    }
    session.kill();
}

#[test]
fn agent_browser_code_terminal_tasks_git_and_debug_paths_respond() {
    if std::env::var("GLASS_E2E").ok().as_deref() != Some("1") {
        return;
    }
    let root = workspace_root();
    let fake_core = fake_core_binary(&root);
    let mut session = Session::start_with_core_binary(&binary(), &root, 118, 32, Some(&fake_core));
    assert!(
        session.wait_for("GLASS", Duration::from_secs(8)),
        "first frame never rendered"
    );
    session.wait_for_agent_surface();

    assert!(
        session.wait_for("▌", Duration::from_secs(5)),
        "Agent composer was not ready immediately\n{}",
        session.output_tail()
    );
    session.send(b"\x1b");
    session.settle(Duration::from_millis(300));

    send_alt_digit(&mut session, b'2');
    assert!(
        session.wait_for("FILES", Duration::from_secs(5)),
        "Code surface did not render\n{}",
        session.output_tail()
    );
    session.send(b"i");
    assert!(
        session.wait_for("EDITOR", Duration::from_secs(1)),
        "Code editor did not open\n{}",
        session.output_tail()
    );
    session.send(b"\x1ba");
    assert!(
        session.wait_for_composer_text("Do not edit files", Duration::from_secs(5)),
        "Alt-A did not hand the focused editor context to the agent\n{}",
        session.output_tail()
    );
    session.send(b"\x1b");
    session.settle(Duration::from_millis(300));

    send_alt_digit(&mut session, b'3');
    assert!(
        session.wait_for_screen("No page open", Duration::from_secs(5)),
        "Browser surface did not render\n{}",
        session.output_tail()
    );
    session.send(b"\x0b");
    session.send_slowly(b"browser view\r", Duration::from_millis(20));
    assert!(
        session.wait_for("Semantic inspection", Duration::from_secs(5))
            || session.wait_for("Live view", Duration::from_secs(1))
            || session.wait_for("live pixels are disabled", Duration::from_secs(1)),
        "browser visual toggle did not report a result\n{}",
        session.output_tail()
    );

    send_alt_digit(&mut session, b'4');
    assert!(
        session.wait_for("TERMINAL", Duration::from_secs(5)),
        "Terminal surface did not render\n{}",
        session.output_tail()
    );
    session.send(b"s");
    assert!(
        session.wait_for("No deve", Duration::from_secs(5))
            || session.wait_for("Development suite", Duration::from_secs(1)),
        "terminal development-suite action did not report a result\n{}",
        session.output_tail()
    );
    session.send(b"\x1b");
    session.settle(Duration::from_millis(300));

    send_alt_digit(&mut session, b'5');
    assert!(
        session.wait_for("GIT", Duration::from_secs(5)),
        "Git surface did not render\n{}",
        session.output_tail()
    );
    session.send(b"d");
    assert!(
        session.wait_for("DIFF", Duration::from_secs(5)),
        "Git diff action did not report a result\n{}",
        session.output_tail()
    );
    session.send(b"\x1b");
    session.settle(Duration::from_millis(300));

    // The contextual Tasks view mirrors Core conversation lifecycle and keeps
    // host-managed task flows visibly separate. Reach it through the unified
    // slash catalogue rather than an obsolete task-only command menu.
    send_alt_digit(&mut session, b'1');
    assert!(
        session.wait_for_screen("CORE  ", Duration::from_secs(5)),
        "return to the Agent workspace failed\n{}",
        session.output_tail()
    );
    session.send(b"\x15"); // Clear the prior Code-context draft; slash is literal in non-empty text.
    session.settle(Duration::from_millis(200));
    session.send(b"/");
    assert!(
        session.wait_for("GLASS", Duration::from_secs(5)),
        "unified command catalogue did not expose Glass task navigation\n{}",
        session.output_tail()
    );
    session.send(b"open task tracking");
    assert!(
        session.wait_for("Open task tracking", Duration::from_secs(5)),
        "Glass Tasks action was not filterable from slash\n{}",
        session.output_tail()
    );
    session.send(b"\r");
    assert!(
        session.wait_for("TASKS", Duration::from_secs(5)),
        "Tasks view did not open from the slash catalogue\n{}",
        session.output_tail()
    );
    assert!(
        session.wait_for("CORE CONVERSATIONS", Duration::from_secs(5))
            || session.wait_for("No Core conversations yet", Duration::from_secs(1)),
        "Tasks view omitted the Core conversation lifecycle panel\n{}",
        session.output_tail()
    );

    session.kill();
    let _ = std::fs::remove_file(fake_core);
}

#[test]
fn slash_workspace_action_runs_and_renders_a_named_terminal_process() {
    if std::env::var("GLASS_E2E").ok().as_deref() != Some("1") {
        return;
    }
    let root = workspace_root();
    let fake_core = fake_core_binary(&root);
    let mut session = Session::start_with_core_binary(&binary(), &root, 110, 30, Some(&fake_core));
    assert!(session.wait_for("GLASS", Duration::from_secs(8)));
    session.wait_for_agent_surface();

    // Start from the always-ready Agent composer, discover the Glass action
    // through `/`, complete its documented argument template, and run a short
    // harmless process only inside this disposable PTY project.
    session.send(b"/");
    session.send_slowly(b"start dev server", Duration::from_millis(20));
    session.settle(Duration::from_millis(400));
    let completion_offset = session.output().len();
    session.send(b"\t");
    assert!(
        session.wait_for_output_after(
            completion_offset,
            "/glass process start dev COMMAND",
            Duration::from_secs(5)
        ),
        "Tab did not complete the filtered Glass action"
    );
    session.send(&[0x7f; "dev COMMAND".len()]);
    session.send_slowly(
        b"e2e printf GLASS_PROCESS_OK; sleep 1; printf GLASS_PROCESS_DONE",
        Duration::from_millis(20),
    );
    session.send(b"\r");
    assert!(
        session.wait_for("Enter/Y approve", Duration::from_secs(5)),
        "human-initiated project process did not show its explicit run confirmation\n{}",
        session.visible_output()
    );
    session.send(b"\r");
    assert!(
        session.wait_for("exited", Duration::from_secs(10)),
        "the named process did not settle to an exited state\n{}",
        session.output_tail()
    );
    assert!(session.visible_output().contains("e2e"));

    // Retrieve the captured PTY output through the same slash-discovered Glass
    // action a user can use later; this also proves the named process and its
    // output remain addressable after exit.
    send_alt_digit(&mut session, b'1');
    session.send(b"/");
    session.send_slowly(b"View logs", Duration::from_millis(20));
    session.settle(Duration::from_millis(400));
    let logs_completion_offset = session.output().len();
    session.send(b"\t");
    assert!(session.wait_for_output_after(
        logs_completion_offset,
        "/glass process logs NAME",
        Duration::from_secs(5)
    ));
    session.send(&[0x7f; "NAME".len()]);
    session.send(b"e2e\r");
    assert!(
        session.wait_for("GLASS_PROCESS_DONE", Duration::from_secs(8)),
        "captured output was not available through the process logs action\n{}",
        session.output_tail()
    );

    session.kill();
    let _ = std::fs::remove_file(fake_core);
}

#[test]
fn core_settings_palette_stays_in_glass_and_reads_session_details() {
    if std::env::var("GLASS_E2E").ok().as_deref() != Some("1") {
        return;
    }
    let root = workspace_root();
    let state_dir = root.join(".glass");
    std::fs::create_dir_all(&state_dir).unwrap();
    std::fs::write(state_dir.join("e2e-core-request-log"), "enabled").unwrap();
    let fake_core = fake_core_binary(&root);
    let mut session = Session::start_with_core_binary(&binary(), &root, 100, 30, Some(&fake_core));
    assert!(session.wait_for("GLASS", Duration::from_secs(8)));
    session.wait_for_agent_surface();
    assert!(session.wait_for_screen("CORE  ", Duration::from_secs(5)));
    start_core_conversation(&mut session, "assistant", "settings panel fixture");

    let palette_offset = session.buffer.len();
    session.send(b"/");
    assert!(session.wait_for_output_after(palette_offset, "/compact", Duration::from_secs(5)));
    session.send_slowly(b"agent settings", Duration::from_millis(20));
    assert!(session.wait_for("Core settings · provider and model", Duration::from_secs(5)));
    let completion_offset = session.buffer.len();
    session.send(b"\t");
    assert!(session.wait_for_output_after(
        completion_offset,
        "/glass agent settings",
        Duration::from_secs(5)
    ));
    session.send(b"\r");
    assert!(
        session.wait_for_screen("Choose a model below", Duration::from_secs(8)),
        "settings action did not open in Glass\n{}",
        session.output_tail()
    );
    assert!(session.wait_for("tool mode: mixed", Duration::from_secs(5)));
    assert!(session.visible_output().contains("claude-opus-4"));
    assert!(
        !session.visible_output().contains("FIXTURE_SECRET_ENV"),
        "the safe settings panel must not reveal credential environment names"
    );

    let request_log =
        std::fs::read_to_string(state_dir.join("e2e-core-requests.jsonl")).unwrap_or_default();
    assert!(request_log.contains("session/describe"), "{request_log}");
    assert!(request_log.contains("models/list"), "{request_log}");
    assert!(
        !request_log.contains("turn/prompt"),
        "settings discovery must not send a provider prompt"
    );
    assert!(
        session.child.try_wait().unwrap().is_none(),
        "Glass must remain active"
    );

    session.kill();
    let _ = std::fs::remove_file(fake_core);
}

#[test]
fn git_file_selection_opens_the_focused_diff_in_place() {
    if std::env::var("GLASS_E2E").ok().as_deref() != Some("1") {
        return;
    }
    let root = git_workspace_root();
    let mut session = Session::start(&binary(), &root, 118, 32);
    assert!(
        session.wait_for("GLASS", Duration::from_secs(8)),
        "first frame never rendered"
    );
    session.wait_for_agent_surface();
    send_alt_digit(&mut session, b'5');
    assert!(
        session.wait_for_visible("a-first.txt", Duration::from_secs(8)),
        "Git file list never rendered\n{}",
        session.output_tail()
    );
    session.send(b"\x1b[B");
    session.send(b"\r");
    assert!(
        session.wait_for_visible("b-second change", Duration::from_secs(8)),
        "Enter did not load the focused second-file diff\n{}",
        session.output_tail()
    );

    session.send(b"\x1b");
    session.settle(Duration::from_millis(300));
    session.send(b"\x1b[A");
    session.send(b"\r");
    assert!(
        session.wait_for_visible("a-first change", Duration::from_secs(8)),
        "Up and Enter did not load the first-file diff\n{}",
        session.output_tail()
    );
    session.kill();
}

#[test]
fn code_editor_accepts_and_saves_typed_text_through_pty() {
    if std::env::var("GLASS_E2E").ok().as_deref() != Some("1") {
        return;
    }
    let root = workspace_root();
    std::fs::create_dir_all(root.join("src")).expect("create source directory");
    let source = root.join("src/main.rs");
    std::fs::write(&source, "fn main() {}\n").expect("write source file");
    let mut session = Session::start(&binary(), &root, 100, 28);
    assert!(
        session.wait_for("GLASS", Duration::from_secs(8)),
        "first frame never rendered"
    );
    session.wait_for_agent_surface();
    send_alt_digit(&mut session, b'2');
    assert!(
        session.wait_for_visible("FILES", Duration::from_secs(5)),
        "Code surface did not render\n{}",
        session.output_tail()
    );
    session.send_slowly(b":open src/main.rs\r", Duration::from_millis(35));
    assert!(
        session.wait_for_visible("EDITOR", Duration::from_secs(5)),
        "file did not open in the editor\n{}",
        session.output_tail()
    );
    session.send(b"i");
    assert!(
        session.wait_for_visible("INSERT", Duration::from_secs(3)),
        "editor did not enter insert mode\n{}",
        session.output_tail()
    );
    session.send_slowly(b"// PTY saved\r", Duration::from_millis(35));
    session.send(b"\x13");
    let deadline = Instant::now() + Duration::from_secs(5);
    while Instant::now() < deadline
        && std::fs::read_to_string(&source).ok().as_deref() != Some("// PTY saved\nfn main() {}\n")
    {
        session.settle(Duration::from_millis(50));
    }
    assert_eq!(
        std::fs::read_to_string(&source).expect("read saved source"),
        "// PTY saved\nfn main() {}\n",
        "Ctrl-S did not persist the editor buffer\n{}",
        session.output_tail()
    );
    session.kill();
    std::fs::remove_dir_all(root).expect("remove temporary workspace");
}

#[test]
fn lsp_workspace_rename_reviews_and_applies_all_files_in_pty() {
    if std::env::var("GLASS_E2E").ok().as_deref() != Some("1") {
        return;
    }
    let root = workspace_root();
    std::fs::create_dir_all(root.join("src")).expect("create source directory");
    let first = root.join("src/first.rs");
    let second = root.join("src/second.rs");
    let original_first = "// unsaved first\nfn old_name() {}\n";
    let original_second = "// unsaved second\nold_name();\n";
    std::fs::write(&first, original_first).expect("write first source file");
    std::fs::write(&second, original_second).expect("write second source file");
    let fixture = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures/fake_lsp_workspace_edit.py");
    let fake_core = fake_core_binary_with_mode("mixed");
    let mut session = Session::start_with_core_binary(&binary(), &root, 100, 30, Some(&fake_core));

    send_alt_digit(&mut session, b'2');
    assert!(session.wait_for_visible("FILES", Duration::from_secs(5)));
    for path in ["src/first.rs", "src/second.rs", "src/first.rs"] {
        session.send_slowly(
            format!(":open {path}\r").as_bytes(),
            Duration::from_millis(20),
        );
        assert!(
            session.wait_for_screen("Esc back", Duration::from_secs(5)),
            "Code did not open {path}\n{}",
            session.output_tail()
        );
        session.clear_output();
        session.send(b"\x1b");
        assert!(
            session.wait_for_visible("FILES", Duration::from_secs(5)),
            "Escape did not return from the editor to Code\n{}",
            session.output_tail()
        );
    }

    let start_offset = session.buffer.len();
    session.send_slowly(
        format!(":lsp start fixture python3 {}\r", fixture.display()).as_bytes(),
        Duration::from_millis(10),
    );
    assert!(
        session.wait_for_output_after(
            start_offset,
            "one-use confirmation required",
            Duration::from_secs(8),
        ),
        "LSP start did not ask for its normal confirmation\n{}",
        session.output_tail()
    );
    let start_result_offset = session.buffer.len();
    session.send(b"y");
    assert!(
        session.wait_for_output_after(
            start_result_offset,
            "Completed glass.lsp.start",
            Duration::from_secs(8),
        ),
        "LSP fixture did not start\n{}",
        session.output_tail()
    );
    let rename_offset = session.buffer.len();
    session.send_slowly(
        b":lsp rename fixture src/first.rs 2 4 new_name\r",
        Duration::from_millis(10),
    );
    assert!(
        session.wait_for_output_after(rename_offset, "RENAME PREVIEW", Duration::from_secs(8),),
        "LSP WorkspaceEdit was not previewed in Code\n{}",
        session.output_tail()
    );
    assert!(
        session.wait_for_visible("RENAME PREVIEW", Duration::from_secs(5)),
        "LSP proposal did not enter the per-file review state\n{}",
        session.output_tail()
    );
    assert_eq!(std::fs::read_to_string(&first).unwrap(), original_first);
    assert_eq!(std::fs::read_to_string(&second).unwrap(), original_second);

    session.send(b"\x1b[C");
    assert!(session.wait_for_screen("2/2", Duration::from_secs(5)));
    capture_pty_frame("rename-review", 100, 30, &session.buffer);
    session.send(b"a");
    assert!(
        session.wait_for_screen("Applied rename in 2", Duration::from_secs(8)),
        "{}",
        session.output_tail()
    );
    assert_eq!(std::fs::read_to_string(&first).unwrap(), original_first);
    assert_eq!(std::fs::read_to_string(&second).unwrap(), original_second);
    for (path, expected) in [
        ("src/first.rs", "// unsaved first\nfn new_name() {}\n"),
        ("src/second.rs", "// unsaved second\nnew_name();\n"),
    ] {
        session.send_slowly(
            format!(":open {path}\r").as_bytes(),
            Duration::from_millis(15),
        );
        assert!(session.wait_for_screen("EDITOR", Duration::from_secs(5)));
        session.send(b"\x13");
        session.settle(Duration::from_secs(1));
        assert_eq!(
            std::fs::read_to_string(root.join(path)).unwrap(),
            expected,
            "{}",
            session.output_tail()
        );
        session.send(b"\x1b");
        assert!(session.wait_for_screen("FILES", Duration::from_secs(5)));
    }
    session.kill();
    let _ = std::fs::remove_file(fake_core);
}

#[test]
fn rust_analyzer_workspace_rename_is_applied_as_one_review_in_pty() {
    if std::env::var("GLASS_RUST_ANALYZER_E2E").ok().as_deref() != Some("1") {
        return;
    }
    if !Command::new("rust-analyzer")
        .arg("--version")
        .output()
        .is_ok_and(|output| output.status.success())
    {
        return;
    }
    let root = workspace_root();
    std::fs::create_dir_all(root.join("src")).expect("create Rust source directory");
    std::fs::write(
        root.join("Cargo.toml"),
        "[package]\nname='glass_pty_rust_analyzer'\nversion='0.1.0'\nedition='2024'\n",
    )
    .expect("write Rust fixture manifest");
    let first = root.join("src/lib.rs");
    let second = root.join("src/call.rs");
    let original_first = "pub mod call;\npub fn legacy_name() {}\n";
    let original_second = "pub fn invoke() { crate::legacy_name(); }\n";
    std::fs::write(&first, original_first).expect("write declaration file");
    std::fs::write(&second, original_second).expect("write call-site file");
    let check = Command::new("cargo")
        .args(["check", "--offline", "--manifest-path"])
        .arg(root.join("Cargo.toml"))
        .status()
        .expect("check local Rust analyzer fixture");
    assert!(check.success());

    let fake_core = fake_core_binary_with_mode("mixed");
    let data_home = root.join("xdg-data");
    let mut session = Session::start_with_data_home_options(
        &binary(),
        &root,
        180,
        32,
        Some(&fake_core),
        Some(&data_home),
    );

    send_alt_digit(&mut session, b'2');
    assert!(session.wait_for_visible("FILES", Duration::from_secs(5)));
    for path in ["src/lib.rs", "src/call.rs"] {
        let offset = session.buffer.len();
        session.send_slowly(
            format!(":open {path}\r").as_bytes(),
            Duration::from_millis(20),
        );
        assert!(session.wait_for_output_after(offset, "Esc back", Duration::from_secs(5)));
        session.send(b"\x1b");
        assert!(session.wait_for_visible("FILES", Duration::from_secs(5)));
    }
    // File opens can leave a workspace snapshot reconciliation holding the
    // workspace mutex briefly. Start the local server after that deterministic
    // setup work settles so the PTY measures the LSP path, not this lock race.
    session.settle(Duration::from_secs(5));

    let mut start_offset = None;
    for attempt in 0..4 {
        let offset = session.buffer.len();
        session.send_slowly(
            b":lsp start rust-analyzer rust-analyzer\r",
            Duration::from_millis(20),
        );
        let deadline = Instant::now() + Duration::from_secs(8);
        let mut contended = false;
        while Instant::now() < deadline {
            session.settle(Duration::from_millis(200));
            let output = &session.buffer[offset.min(session.buffer.len())..];
            if output
                .windows(b"one-use confirmation required".len())
                .any(|window| window == b"one-use confirmation required")
            {
                start_offset = Some(offset);
                break;
            }
            if output
                .windows(b"workspace busy with a background operation".len())
                .any(|window| window == b"workspace busy with a background operation")
            {
                // The router returns before starting a server when its
                // non-blocking workspace lock reports contention. Wait for
                // the snapshot worker to settle before the next attempt.
                contended = true;
                break;
            }
        }
        if start_offset.is_some() {
            break;
        }
        if contended && attempt < 3 {
            session.settle(Duration::from_secs(1));
            continue;
        }
        break;
    }
    assert!(
        start_offset.is_some(),
        "rust-analyzer start did not request scoped confirmation after bounded lock-contention handling\n{}",
        session.output_tail()
    );
    let confirmation_offset = session.buffer.len();
    session.send(b"y");
    assert!(
        session.wait_for_output_after(
            confirmation_offset,
            "Completed glass.lsp.start",
            Duration::from_secs(15)
        ),
        "rust-analyzer did not start\n{}",
        session.output_tail()
    );

    let mut rename_offset = None;
    for attempt in 0..4 {
        let offset = session.buffer.len();
        session.send_slowly(
            b":lsp rename rust-analyzer src/lib.rs 2 8 modern_name\r",
            Duration::from_millis(15),
        );
        let deadline = Instant::now() + Duration::from_secs(20);
        let mut contended = false;
        while Instant::now() < deadline {
            session.settle(Duration::from_millis(200));
            let output = &session.buffer[offset.min(session.buffer.len())..];
            if output
                .windows(b"LSP rename preview".len())
                .any(|window| window == b"LSP rename preview")
            {
                rename_offset = Some(offset);
                break;
            }
            if output
                .windows(b"workspace busy with a background operation".len())
                .any(|window| window == b"workspace busy with a background operation")
            {
                // A non-blocking workspace lock fails before the rename tool
                // runs, so retry only after observing that precise conflict.
                contended = true;
                break;
            }
        }
        if rename_offset.is_some() {
            break;
        }
        if contended && attempt < 3 {
            session.settle(Duration::from_secs(1));
            continue;
        }
        break;
    }
    let Some(rename_offset) = rename_offset else {
        panic!(
            "real rust-analyzer WorkspaceEdit did not reach Code review after bounded lock-contention handling\n{}",
            session.output_tail()
        );
    };
    assert!(
        session.wait_for_raw_after(rename_offset, "RENAME PREVIEW", Duration::from_secs(5)),
        "real rust-analyzer proposal did not show per-file review controls\n{}",
        session.output_tail()
    );
    assert_eq!(std::fs::read_to_string(&first).unwrap(), original_first);
    assert_eq!(std::fs::read_to_string(&second).unwrap(), original_second);

    session.settle(Duration::from_secs(1));
    session.send(b"a");
    assert!(session.wait_for_screen("Applied rename in", Duration::from_secs(8)));
    session.send_slowly(b":open src/lib.rs\r", Duration::from_millis(15));
    assert!(session.wait_for_screen("EDITOR", Duration::from_secs(8)));
    session.send(b"\x13");
    let first_expected = "pub mod call;\npub fn modern_name() {}\n";
    let first_deadline = Instant::now() + Duration::from_secs(8);
    while Instant::now() < first_deadline
        && std::fs::read_to_string(&first).ok().as_deref() != Some(first_expected)
    {
        session.settle(Duration::from_millis(100));
    }
    assert_eq!(
        std::fs::read_to_string(&first).unwrap(),
        first_expected,
        "real rust-analyzer declaration proposal was not saved; first={:?}, second={:?}\n{}",
        std::fs::read_to_string(&first),
        std::fs::read_to_string(&second),
        session.output_tail()
    );
    assert_eq!(std::fs::read_to_string(&second).unwrap(), original_second);

    session.clear_output();
    session.send(b"\x1b");
    assert!(session.wait_for_visible("FILES", Duration::from_secs(5)));
    let second_open_offset = session.buffer.len();
    session.send_slowly(b":open src/call.rs\r", Duration::from_millis(20));
    assert!(session.wait_for_output_after(second_open_offset, "Esc back", Duration::from_secs(5)));

    session.settle(Duration::from_secs(1));
    session.send(b"\x13");
    let second_expected = "pub fn invoke() { crate::modern_name(); }\n";
    let second_deadline = Instant::now() + Duration::from_secs(8);
    while Instant::now() < second_deadline
        && std::fs::read_to_string(&second).ok().as_deref() != Some(second_expected)
    {
        session.settle(Duration::from_millis(100));
    }
    assert_eq!(std::fs::read_to_string(&second).unwrap(), second_expected);
    session.kill();
    let _ = std::fs::remove_file(fake_core);
}

#[test]
fn git_stage_and_commit_work_in_an_isolated_local_repository() {
    if std::env::var("GLASS_E2E").ok().as_deref() != Some("1") {
        return;
    }
    let root = git_workspace_root();
    std::fs::write(root.join(".git/info/exclude"), ".glass/\n")
        .expect("exclude Glass runtime state from Git changes");
    let mut session = Session::start(&binary(), &root, 110, 30);
    assert!(
        session.wait_for("GLASS", Duration::from_secs(8)),
        "first frame never rendered"
    );
    session.wait_for_agent_surface();
    send_alt_digit(&mut session, b'5');
    assert!(
        session.wait_for_visible("a-first.txt", Duration::from_secs(8)),
        "Git surface did not load the isolated repository\n{}",
        session.output_tail()
    );

    let stage_confirmation_offset = session.buffer.len();
    session.send_slowly(b":git stage .\r", Duration::from_millis(30));
    assert!(
        session.wait_for_output_after(
            stage_confirmation_offset,
            "one-use confirmation required",
            Duration::from_secs(5),
        ),
        "staging did not request confirmation\n{}",
        session.output_tail()
    );
    let stage_result_offset = session.buffer.len();
    session.send(b"y");
    assert!(
        session.wait_for_output_after(
            stage_result_offset,
            "Completed glass.git.stage",
            Duration::from_secs(8)
        ),
        "staging did not report its result\n{}",
        session.output_tail()
    );
    let staged = Command::new("git")
        .current_dir(&root)
        .args(["diff", "--cached", "--name-only"])
        .output()
        .expect("inspect staged files");
    assert!(staged.status.success());
    assert_eq!(
        String::from_utf8_lossy(&staged.stdout).lines().count(),
        2,
        "the TUI stage action should stage both modified fixture files"
    );

    // Verify unstage against the disposable repository before staging again
    // for the commit path. This catches a UI action that only changes its
    // status label without updating the real index.
    let unstage_confirmation_offset = session.buffer.len();
    session.send_slowly(b":git unstage .\r", Duration::from_millis(30));
    assert!(
        session.wait_for_output_after(
            unstage_confirmation_offset,
            "one-use confirmation required",
            Duration::from_secs(5),
        ),
        "unstaging did not request confirmation\n{}",
        session.output_tail()
    );
    let unstage_result_offset = session.buffer.len();
    session.send(b"y");
    assert!(session.wait_for_output_after(
        unstage_result_offset,
        "glass.git.unstage",
        Duration::from_secs(8)
    ));
    let unstage_deadline = Instant::now() + Duration::from_secs(8);
    loop {
        let unstaged = Command::new("git")
            .current_dir(&root)
            .args(["diff", "--cached", "--name-only"])
            .output()
            .expect("inspect index after unstage");
        assert!(unstaged.status.success());
        if unstaged.stdout.is_empty() {
            break;
        }
        assert!(
            Instant::now() < unstage_deadline,
            "TUI unstage did not clear the temporary repository index"
        );
        session.settle(Duration::from_millis(100));
    }

    let restage_confirmation_offset = session.buffer.len();
    session.send_slowly(b":git stage .\r", Duration::from_millis(30));
    assert!(
        session.wait_for_output_after(
            restage_confirmation_offset,
            "one-use confirmation required",
            Duration::from_secs(5),
        ),
        "restaging did not request confirmation\n{}",
        session.output_tail()
    );
    let restage_result_offset = session.buffer.len();
    session.send(b"y");
    assert!(session.wait_for_output_after(
        restage_result_offset,
        "glass.git.stage",
        Duration::from_secs(8)
    ));
    let restage_deadline = Instant::now() + Duration::from_secs(8);
    loop {
        let restaged = Command::new("git")
            .current_dir(&root)
            .args(["diff", "--cached", "--name-only"])
            .output()
            .expect("inspect index after restage");
        assert!(restaged.status.success());
        if String::from_utf8_lossy(&restaged.stdout).lines().count() == 2 {
            break;
        }
        assert!(
            Instant::now() < restage_deadline,
            "TUI stage did not restore both fixture files to the temporary index"
        );
        session.settle(Duration::from_millis(100));
    }

    let mut commit_confirmation_visible = false;
    for _ in 0..8 {
        let commit_confirmation_offset = session.buffer.len();
        session.send_slowly(b":git commit PTY local commit\r", Duration::from_millis(30));
        if session.wait_for_output_after(
            commit_confirmation_offset,
            "one-use confirmation required",
            Duration::from_secs(5),
        ) {
            commit_confirmation_visible = true;
            break;
        }
        assert!(
            session.wait_for_output_after(
                commit_confirmation_offset,
                "workspace busy with a background operation",
                Duration::from_secs(1),
            ),
            "commit did not reach its confirmation or report transient workspace contention\n{}",
            session.output_tail()
        );
        // The exact contention error is returned before the tool is queued,
        // so retrying this human command cannot duplicate a commit.
        session.settle(Duration::from_millis(200));
    }
    assert!(
        commit_confirmation_visible,
        "commit did not request confirmation\n{}",
        session.output_tail()
    );
    let commit_result_offset = session.buffer.len();
    session.send(b"y");
    assert!(
        session.wait_for_output_after(
            commit_result_offset,
            "glass.git.commit",
            Duration::from_secs(8)
        ),
        "commit did not report its result\n{}",
        session.output_tail()
    );
    session.kill();

    let commit = Command::new("git")
        .current_dir(&root)
        .args(["log", "-1", "--format=%s"])
        .output()
        .expect("inspect local commit");
    assert!(commit.status.success());
    assert_eq!(
        String::from_utf8_lossy(&commit.stdout).trim(),
        "PTY local commit"
    );
    let status = Command::new("git")
        .current_dir(&root)
        .args(["status", "--porcelain"])
        .output()
        .expect("inspect local repository status");
    assert!(status.status.success());
    assert!(
        status.stdout.is_empty(),
        "the local commit should leave a clean tree"
    );
    std::fs::remove_dir_all(root).expect("remove temporary Git workspace");
}

#[test]
fn resident_secret_prompt_submit_decline_and_expiry_are_masked_in_real_pty() {
    if std::env::var("GLASS_E2E").ok().as_deref() != Some("1") {
        return;
    }

    const SENTINEL: &str = "offline-secret-sentinel";

    fn find_secret_result_files(root: &std::path::Path, found: &mut Vec<std::path::PathBuf>) {
        let Ok(entries) = std::fs::read_dir(root) else {
            return;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            if path.is_dir() {
                find_secret_result_files(&path, found);
            } else if path
                .file_name()
                .is_some_and(|name| name == "fixture-secret-results.jsonl")
            {
                found.push(path);
            }
        }
    }

    fn assert_no_secret_files(root: &std::path::Path, sentinel: &str) {
        let mut pending = vec![root.to_path_buf()];
        while let Some(directory) = pending.pop() {
            let Ok(entries) = std::fs::read_dir(&directory) else {
                continue;
            };
            for entry in entries.flatten() {
                let path = entry.path();
                if path.is_dir() {
                    pending.push(path);
                } else if let Ok(contents) = std::fs::read(&path) {
                    assert!(
                        !contents
                            .windows(sentinel.len())
                            .any(|window| window == sentinel.as_bytes()),
                        "secret sentinel was persisted in {}",
                        path.display()
                    );
                }
            }
        }
    }

    for (mode, expected_status) in [
        ("secret-input", "answered"),
        ("secret-input", "cancelled"),
        ("secret-input-expiring", "cancelled"),
    ] {
        let root = workspace_root();
        let data_home = root.join("xdg-data");
        std::fs::create_dir_all(&data_home).unwrap();
        let fake_core = fake_core_binary_with_mode(mode);
        let mut session = Session::start_with_data_home_options(
            &binary(),
            &root,
            100,
            30,
            Some(&fake_core),
            Some(&data_home),
        );
        assert!(session.wait_for("GLASS", Duration::from_secs(8)));
        session.wait_for_agent_surface();

        let mut spawned = false;
        for _ in 0..3 {
            start_core_conversation(&mut session, "assistant", "request a fixture credential");
            let deadline = Instant::now() + Duration::from_secs(8);
            while Instant::now() < deadline {
                let visible = session.visible_output();
                if visible.contains("agent-0002") {
                    spawned = true;
                    break;
                }
                if visible.contains("background operation") {
                    break;
                }
                session.settle(Duration::from_millis(100));
            }
            if spawned {
                break;
            }
            session.settle(Duration::from_millis(250));
        }
        assert!(
            spawned,
            "resident agent was not created\n{}",
            session.output_tail()
        );
        send_ctrl_shift_t(&mut session);
        assert!(session.wait_for_visible("PROJECT THREADS", Duration::from_secs(5)));
        assert!(
            session.wait_for("idle", Duration::from_secs(12)),
            "spawned resident agent never became ready\n{}",
            session.output_tail()
        );
        session.send(b"\r");
        assert!(session.wait_for_screen("CORE  ", Duration::from_secs(5)));
        session.clear_output();
        session.send_slowly(b"request a fixture secret", Duration::from_millis(10));
        assert!(session.wait_for_composer_text("request a fixture secret", Duration::from_secs(5)));
        session.send(b"\r");
        assert!(
            session.wait_for("Core requests a scoped secret", Duration::from_secs(12)),
            "secret prompt did not appear for {mode}\n{}",
            session.output_tail()
        );
        assert!(session.wait_for("Destination: https://example.test", Duration::from_secs(3)));

        let mut post_secret_offset = session.buffer.len();
        match expected_status {
            "answered" => {
                session.settle(Duration::from_millis(250));
                session.send_slowly(SENTINEL.as_bytes(), Duration::from_millis(15));
                assert!(
                    session.wait_for_visible(
                        &"•".repeat(SENTINEL.chars().count()),
                        Duration::from_secs(3),
                    ),
                    "secret prompt did not render only masking bullets\n{}",
                    session.output_tail()
                );
                post_secret_offset = session.buffer.len();
                session.send(b"\r");
            }
            "cancelled" if mode == "secret-input" => {
                post_secret_offset = session.buffer.len();
                session.send(b"\x1b[27u");
            }
            "cancelled" => {
                assert!(
                    session.wait_for("value expires automatically", Duration::from_secs(2)),
                    "expiry prompt copy did not render\n{}",
                    session.output_tail()
                );
            }
            _ => unreachable!(),
        }

        let storage_root = root.join(".glass");
        let mut result_files = Vec::new();
        let deadline = Instant::now() + Duration::from_secs(8);
        let result = loop {
            result_files.clear();
            find_secret_result_files(&storage_root, &mut result_files);
            find_secret_result_files(&data_home, &mut result_files);
            if let Some(path) = result_files.first() {
                let contents = std::fs::read_to_string(path).unwrap_or_default();
                if contents.contains(expected_status) {
                    break contents;
                }
            }
            assert!(
                Instant::now() < deadline,
                "fake Core did not observe the expected {expected_status} response for {mode}\n{}",
                session.output_tail()
            );
            session.settle(Duration::from_millis(100));
        };
        assert!(result.contains(&format!("\"status\":\"{expected_status}\"")));
        if expected_status == "answered" {
            assert!(result.contains("\"secretMatchesSentinel\":true"));
        }
        if mode.starts_with("secret-input") {
            assert!(
                session.wait_for_output_after(post_secret_offset, "Idle", Duration::from_secs(8)),
                "completed secret request did not return to the normal Agent frame\n{}",
                session.output_tail()
            );
            assert!(
                !session
                    .visible_output_from(post_secret_offset)
                    .contains("Core requests a scoped secret"),
                "expired secret prompt remained visible after Core settled\n{}",
                session.output_tail()
            );
        }
        assert!(
            !session
                .buffer
                .windows(SENTINEL.len())
                .any(|window| window == SENTINEL.as_bytes()),
            "secret sentinel appeared in the raw PTY stream for {mode}"
        );
        assert_no_secret_files(&root, SENTINEL);
        session.kill();
        assert_no_secret_files(&root, SENTINEL);
        let _ = std::fs::remove_file(fake_core);
        std::fs::remove_dir_all(root).expect("remove isolated resident secret PTY workspace");
    }
}

#[test]
fn resident_subagents_view_is_read_only_live_and_preserves_main_draft_in_real_pty() {
    if std::env::var("GLASS_E2E").ok().as_deref() != Some("1") {
        return;
    }

    const PARENT_TOP: &str = "PARENT_TOP_SENTINEL";
    const PARENT_BOTTOM: &str = "PARENT_BOTTOM_SENTINEL";
    const MAIN_DRAFT: &str = "MAIN_DRAFT_TAIL";
    const INSERTION: &str = "INSERT_";
    const FINISHED_OUTPUT: &str = "CHILD_OUTPUT_SECOND_CHUNK";
    const ROLE: &str = "handoff-checker";

    let root = workspace_root();
    let glass_dir = root.join(".glass");
    std::fs::create_dir_all(&glass_dir).unwrap();
    std::fs::write(glass_dir.join("e2e-core-request-log"), "enabled").unwrap();
    let data_home = root.join("xdg-data");
    std::fs::create_dir_all(&data_home).unwrap();
    let fake_core = fake_core_binary_with_mode("subagents-viewer");
    let mut session = Session::start_with_data_home_options(
        &binary(),
        &root,
        120,
        40,
        Some(&fake_core),
        Some(&data_home),
    );
    assert!(session.wait_for("GLASS", Duration::from_secs(8)));

    start_core_conversation_in_current_palette(&mut session, ROLE, "read-only viewer fixture");
    send_ctrl_shift_t(&mut session);
    assert!(
        session.wait_for_screen("PROJECT THREADS", Duration::from_secs(5)),
        "resident thread picker did not open after spawning\n{}",
        session.output_tail()
    );
    assert!(session.wait_for_screen("handoff-checker · idle", Duration::from_secs(12)));
    session.send(b"/handoff-checker");
    assert!(session.wait_for_screen("Filter 1/", Duration::from_secs(5)));
    session.send(b"\r");
    assert!(session.wait_for_screen_without("PROJECT THREADS", Duration::from_secs(5)));

    session.send_slowly(b"first parent turn", Duration::from_millis(8));
    session.send(b"\r");
    assert!(
        session.wait_for(PARENT_BOTTOM, Duration::from_secs(12)),
        "first parent turn did not settle\n{}",
        session.output_tail()
    );
    let home_offset = session.buffer.len();
    session.send(b"\x1b[H");
    assert!(
        session.wait_for_output_after(home_offset, PARENT_TOP, Duration::from_secs(5)),
        "parent transcript did not scroll to its top\n{}",
        session.output_tail()
    );
    assert!(
        !session
            .visible_output_from(home_offset)
            .contains(PARENT_BOTTOM),
        "parent transcript did not retain the top scroll position"
    );

    session.send_slowly(b"second parent turn", Duration::from_millis(8));
    session.send(b"\r");
    let started_marker = glass_dir.join("e2e-subagents-turn-started");
    let deadline = Instant::now() + Duration::from_secs(8);
    while !started_marker.exists() && Instant::now() < deadline {
        session.settle(Duration::from_millis(100));
    }
    assert!(
        started_marker.exists(),
        "second parent turn did not enter the fake runtime\n{}",
        session.output_tail()
    );

    let registry_path = glass_dir.join("threads/registry.json");
    session.send_slowly(MAIN_DRAFT.as_bytes(), Duration::from_millis(8));
    wait_for_saved_thread_draft(
        &mut session,
        &registry_path,
        ROLE,
        MAIN_DRAFT,
        MAIN_DRAFT.len(),
    );
    for _ in 0..4 {
        session.send(b"\x1b[D");
    }
    wait_for_saved_thread_draft(
        &mut session,
        &registry_path,
        ROLE,
        MAIN_DRAFT,
        MAIN_DRAFT.len() - 4,
    );
    std::fs::write(glass_dir.join("e2e-subagents-open-release"), "release").unwrap();
    let child_started_marker = glass_dir.join("e2e-subagents-child-started");
    let child_deadline = Instant::now() + Duration::from_secs(8);
    while !child_started_marker.exists() && Instant::now() < child_deadline {
        session.settle(Duration::from_millis(100));
    }
    assert!(
        child_started_marker.exists(),
        "fake runtime did not emit the child-start event"
    );
    // The parent transcript was deliberately scrolled to its top above. Keep
    // that position through the turn, then explicitly follow the tail to
    // inspect the newly appended activity card.
    session.send(b"\x1b[F");
    assert!(
        session.wait_for_screen("Subagent 1/1", Duration::from_secs(8)),
        "the delegated child activity card was not projected into the main conversation\n{}",
        session.output_tail()
    );
    session.send(b"e"); // Composer focus still types normally when a child card exists.
    wait_for_saved_thread_draft(
        &mut session,
        &registry_path,
        ROLE,
        "MAIN_DRAFT_eTAIL",
        "MAIN_DRAFT_e".len(),
    );
    session.send(b"\x1b[1;5B"); // Ctrl+Down enters transcript navigation without editing the draft.
    session.send(b"jjjjjjjj");
    let selected_child = (0..6).any(|_| {
        session.send(b"k");
        session.wait_for_screen("Child activity", Duration::from_millis(600))
    });
    assert!(
        selected_child,
        "the activity card was not keyboard-selectable\n{}",
        session.output_tail()
    );
    wait_for_saved_thread_draft(
        &mut session,
        &registry_path,
        ROLE,
        "MAIN_DRAFT_eTAIL",
        "MAIN_DRAFT_e".len(),
    );
    assert!(
        session.wait_for_visible("Assigned task", Duration::from_secs(5)),
        "the card did not reveal the actual assigned task\n{}",
        session.output_tail()
    );
    session.send(b"e");
    assert!(
        session.wait_for_screen("e collapse · Enter watch", Duration::from_secs(5)),
        "the card exchange shortcut did not expand the selected child\n{}",
        session.output_tail()
    );
    session.send(b"\x1b[F"); // Follow the new output revealed by expanding the card.
    assert!(
        session.wait_for_visible(
            "Inspect the parser branch and report the focused contract result",
            Duration::from_secs(5)
        ),
        "the expanded card did not show its Core-provided assignment\n{}",
        session.output_tail()
    );
    std::fs::write(glass_dir.join("e2e-subagents-detail-release"), "release").unwrap();
    assert!(
        session.wait_for_visible("LIVE_CHILD_TEXT_SENTINEL", Duration::from_secs(8)),
        "live child text did not update the main activity card\n{}",
        session.output_tail()
    );
    assert!(
        session.wait_for_visible("bash", Duration::from_secs(5)),
        "live tool start was not shown in the activity card\n{}",
        session.output_tail()
    );
    let viewer_offset = session.buffer.len();
    session.send(b"\r");
    assert!(
        session.wait_for_output_after(viewer_offset, "SUBAGENTS", Duration::from_secs(8)),
        "Enter on the activity card did not open the child viewer\n{}",
        session.output_tail()
    );
    assert!(
        session.wait_for_output_after(viewer_offset, "fixture-child-task", Duration::from_secs(8)),
        "the exact linked child row was not loaded\n{}",
        session.output_tail()
    );
    if !session.wait_for_output_after(viewer_offset, "Tab select", Duration::from_secs(2)) {
        // Some Core snapshots deliver the linked list and entry response in
        // separate worker ticks. If it leaves the viewer on the linked-child
        // list, Enter watches that exact selected child.
        session.send(b"\r");
    }
    assert!(
        session.wait_for_output_after(viewer_offset, "Tab select", Duration::from_secs(8)),
        "the linked child viewer did not open\n{}",
        session.output_tail()
    );
    let watcher_offset = session.buffer.len();
    std::fs::write(glass_dir.join("e2e-subagents-watcher-release"), "release").unwrap();
    let watcher_started = glass_dir.join("e2e-subagents-watcher-started");
    let watcher_deadline = Instant::now() + Duration::from_secs(8);
    while !watcher_started.exists() && Instant::now() < watcher_deadline {
        session.settle(Duration::from_millis(100));
    }
    assert!(
        watcher_started.exists(),
        "fake runtime did not emit a watcher update"
    );
    assert!(
        session.wait_for_output_after(
            watcher_offset,
            "LIVE_CHILD_WATCHER_TEXT_SENTINEL",
            Duration::from_secs(8)
        ),
        "live child text did not update the watcher\n{}",
        session.output_tail()
    );
    assert!(
        session.wait_for_visible("bash", Duration::from_secs(5)),
        "live tool start was not shown\n{}",
        session.output_tail()
    );

    // The viewer owns these keys. Text cannot become a parent turn and Enter
    // can only open the selected read-only tool output.
    session.send_slowly(b"approve abort send", Duration::from_millis(5));
    send_ctrl_c(&mut session);
    assert!(
        !session.wait_for_visible("QUIT?", Duration::from_millis(500)),
        "Ctrl+C escaped the read-only viewer into quit confirmation"
    );
    assert!(
        !session.visible_output().contains("approve abort send"),
        "typed viewer text was rendered or entered into the parent composer"
    );
    let finish_offset = session.buffer.len();
    std::fs::write(glass_dir.join("e2e-subagents-finish-release"), "release").unwrap();
    let finish_emitted = glass_dir.join("e2e-subagents-finish-emitted");
    let finish_deadline = Instant::now() + Duration::from_secs(5);
    while !finish_emitted.exists() && Instant::now() < finish_deadline {
        session.settle(Duration::from_millis(100));
    }
    assert!(
        finish_emitted.exists(),
        "fake runtime did not emit terminal child events"
    );
    assert!(
        session.wait_for_output_after(
            finish_offset,
            "LIVE_TOOL_END_SENTINEL",
            Duration::from_secs(8)
        ),
        "live tool completion did not update the child view\n{}",
        session.output_tail()
    );
    assert!(
        session.wait_for_visible("completed", Duration::from_secs(5)),
        "finished child state was not shown\n{}",
        session.output_tail()
    );
    assert!(
        session.wait_for_screen(
            "Child report · The focused contract check passed",
            Duration::from_secs(5)
        ),
        "the linked viewer omitted the child report\n{}",
        session.terminal.screen().contents()
    );
    assert!(
        session
            .terminal
            .screen()
            .contents()
            .contains("Evidence · fixture output ready")
    );
    let parent_settled = glass_dir.join("e2e-subagents-parent-settled");
    let parent_settled_deadline = Instant::now() + Duration::from_secs(5);
    while !parent_settled.exists() && Instant::now() < parent_settled_deadline {
        session.settle(Duration::from_millis(100));
    }
    assert!(
        parent_settled.exists(),
        "fake runtime did not settle the parent turn"
    );
    session.settle(Duration::from_millis(500));
    let inspector_offset = session.buffer.len();
    session.send(b"\r");
    assert!(
        session.wait_for_output_after(
            inspector_offset,
            "CHILD_OUTPUT_FIRST_CHUNK",
            Duration::from_secs(8)
        ),
        "tool output inspector did not load its first chunk\n{}",
        session.output_tail()
    );
    let second_chunk_offset = session.buffer.len();
    session.send(b"n");
    let first_chunk_bytes = (16 * 1024).to_string();
    let complete_output_bytes = 16 * 1024 + 1 + FINISHED_OUTPUT.len();
    let complete_output_bytes = complete_output_bytes.to_string();
    let shared_prefix = first_chunk_bytes
        .chars()
        .zip(complete_output_bytes.chars())
        .take_while(|(first, complete)| first == complete)
        .count();
    let updated_length_cells = &complete_output_bytes[shared_prefix..];
    assert!(
        session.wait_for_output_after(
            second_chunk_offset,
            updated_length_cells,
            Duration::from_secs(8)
        ),
        "tool output inspector did not update its byte count after the second chunk\n{}",
        session.output_tail()
    );
    // The first chunk is one 16 KiB line; at 120 columns it wraps to more
    // than 140 terminal rows, so advance beyond it before checking the tail.
    session.send(&b"\x1b[6~".repeat(20));
    assert!(
        session.wait_for_visible(FINISHED_OUTPUT, Duration::from_secs(8)),
        "tool output inspector did not load its next chunk\n{}",
        session.output_tail()
    );

    session.send(b"\x1b");
    assert!(session.wait_for_screen("Tab select", Duration::from_secs(5)));
    session.send(b"m");
    assert!(
        session.wait_for_screen_without("SUBAGENTS", Duration::from_secs(8)),
        "viewer did not return to the main conversation\n{}",
        session.output_tail()
    );
    session.send(b"\x1b"); // Return focus to the preserved composer draft.
    session.send_slowly(INSERTION.as_bytes(), Duration::from_millis(8));
    wait_for_saved_thread_draft(
        &mut session,
        &registry_path,
        ROLE,
        "MAIN_DRAFT_eINSERT_TAIL",
        "MAIN_DRAFT_eINSERT_".len(),
    );
    // The existing render regression checks the completed card report at both
    // responsive sizes; this PTY assertion instead verifies the restored draft
    // and cursor after the Main/child-viewer round trip.

    let request_log = std::fs::read_to_string(glass_dir.join("e2e-core-requests.jsonl")).unwrap();
    let requests = request_log
        .lines()
        .map(|line| serde_json::from_str::<serde_json::Value>(line).unwrap())
        .collect::<Vec<_>>();
    for required in [
        "runtime/subagents/list",
        "runtime/subagents/entries",
        "runtime/subagents/entry",
    ] {
        assert!(
            requests.iter().any(|request| request["method"] == required),
            "missing read-only Core request {required}: {request_log}"
        );
    }
    let prompt_count = requests
        .iter()
        .filter(|request| {
            request["method"] == "turn/prompt" || request["method"] == "turn/followUp"
        })
        .count();
    assert_eq!(
        prompt_count, 2,
        "viewer input created an unexpected parent/child turn: {request_log}"
    );
    for forbidden in [
        "turn/steer",
        "turn/cancel",
        "durable/abort",
        "commands/execute",
    ] {
        assert!(
            !requests
                .iter()
                .any(|request| request["method"] == forbidden),
            "viewer dispatched forbidden operation {forbidden}: {request_log}"
        );
    }

    session.kill();
    let _ = std::fs::remove_file(fake_core);
    std::fs::remove_dir_all(root).expect("remove isolated resident subagents PTY workspace");
}

#[test]
fn remote_workbench_reviews_fetches_and_pulls_in_real_pty() {
    if std::env::var("GLASS_E2E").ok().as_deref() != Some("1") {
        return;
    }
    let root = git_workspace_root();
    let _cleanup = TemporaryProjectGuard(root.clone());
    let remote = root.with_extension("sync-remote");
    let _remote_cleanup = TemporaryProjectGuard(remote.clone());
    let other = root.with_extension("sync-other");
    let _other_cleanup = TemporaryProjectGuard(other.clone());
    let git = |dir: &std::path::Path, args: &[&str]| {
        let output = Command::new("git")
            .current_dir(dir)
            .args(args)
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        String::from_utf8(output.stdout).unwrap()
    };
    git(&root, &["restore", "."]);
    git(
        &root,
        &[
            "clone",
            "--bare",
            root.to_str().unwrap(),
            remote.to_str().unwrap(),
        ],
    );
    git(
        &root,
        &["remote", "add", "origin", remote.to_str().unwrap()],
    );
    git(&root, &["fetch", "origin"]);
    git(
        &root,
        &["clone", remote.to_str().unwrap(), other.to_str().unwrap()],
    );
    git(&other, &["config", "user.name", "Glass Test"]);
    git(&other, &["config", "user.email", "glass@example.invalid"]);
    std::fs::write(
        other.join("incoming.txt"),
        "remote work
",
    )
    .unwrap();
    git(&other, &["add", "incoming.txt"]);
    git(&other, &["commit", "-qm", "incoming remote work"]);
    git(&other, &["push"]);
    let head = git(&root, &["rev-parse", "HEAD"]);
    let fake = fake_core_binary(&root);
    let mut session = Session::start_with_core_binary(&binary(), &root, 110, 34, Some(&fake));
    session.wait_for_agent_surface();
    send_alt_digit(&mut session, b'5');
    session.send(b"l");
    assert!(session.wait_for_screen("initial", Duration::from_secs(8)));
    session.send(b"\x15");
    assert!(
        session.wait_for_screen("0 incoming", Duration::from_secs(8)),
        "{}",
        session.output_tail()
    );
    session.send(b"f");
    assert!(session.wait_for_screen("y confirm", Duration::from_secs(5)));
    session.send(b"y");
    assert!(
        session.wait_for_screen("1 incoming", Duration::from_secs(10)),
        "{}",
        session.output_tail()
    );
    capture_pty_frame("remote-workbench", 110, 34, &session.buffer);
    session.send(b"v");
    assert!(session.wait_for_screen("incoming.txt", Duration::from_secs(8)));
    session.send(b"\x1b");
    assert!(session.wait_for_screen("REMOTES", Duration::from_secs(5)));
    session.send(b"l");
    assert!(
        session.wait_for_screen("fast-forward only", Duration::from_secs(5)),
        "{}",
        session.output_tail()
    );
    assert_eq!(git(&root, &["rev-parse", "HEAD"]), head);
    session.send(b"y");
    assert!(
        session.wait_for_screen(
            "Pull fetched tip (fast-forward only) completed",
            Duration::from_secs(10)
        ),
        "{}",
        session.output_tail()
    );
    assert_eq!(
        std::fs::read_to_string(root.join("incoming.txt")).unwrap(),
        "remote work
"
    );
}

#[test]
fn git_lines_stage_and_unstage_selected_changes_in_real_pty() {
    if std::env::var("GLASS_E2E").ok().as_deref() != Some("1") {
        return;
    }
    let root = git_workspace_root();
    let _cleanup = TemporaryProjectGuard(root.clone());
    let git = |args: &[&str]| {
        let output = Command::new("git")
            .current_dir(&root)
            .args(args)
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        String::from_utf8(output.stdout).unwrap()
    };
    git(&["restore", "."]);
    std::fs::write(root.join("00-lines.txt"), "one\ntwo\nthree\nfour\n").unwrap();
    git(&["add", "00-lines.txt"]);
    git(&["commit", "-qm", "line base"]);
    std::fs::write(root.join("00-lines.txt"), "ONE\ntwo\nTHREE\nfour\n").unwrap();
    let fake = fake_core_binary(&root);
    let mut session = Session::start_with_core_binary(&binary(), &root, 110, 34, Some(&fake));
    session.wait_for_agent_surface();
    send_alt_digit(&mut session, b'5');
    assert!(session.wait_for_screen("00-lines.txt", Duration::from_secs(8)));
    session.send(b"d");
    assert!(session.wait_for_screen("+THREE", Duration::from_secs(8)));
    session.send(b"]v");
    assert!(
        session.wait_for_screen("Unstaged LINES", Duration::from_secs(5)),
        "{}",
        session.output_tail()
    );
    session.send(b" j ");
    assert!(session.wait_for_screen("2 selected", Duration::from_secs(5)));
    capture_pty_frame("line-staging", 110, 34, &session.buffer);
    session.send(b"a");
    assert!(session.wait_for_screen("Enter/Y approve", Duration::from_secs(5)));
    assert!(git(&["diff", "--cached", "--", "00-lines.txt"]).is_empty());
    session.send(b"y");
    let deadline = Instant::now() + Duration::from_secs(8);
    while Instant::now() < deadline {
        if git(&["diff", "--cached", "--", "00-lines.txt"]).contains("+ONE") {
            break;
        }
        session.settle(Duration::from_millis(50));
    }
    let staged = git(&["diff", "--cached", "--", "00-lines.txt"]);
    assert!(staged.contains("+ONE"), "{staged}");
    assert!(!staged.contains("+THREE"));
    session.send(b"s");
    assert!(session.wait_for_screen("Staged · 00-lines.txt", Duration::from_secs(8)));
    assert!(session.wait_for_screen_without("+THREE", Duration::from_secs(8)));
    assert!(session.wait_for_screen("+ONE", Duration::from_secs(8)));
    session.send(b"]v");
    assert!(session.wait_for_screen("Staged LINES", Duration::from_secs(5)));
    session.send(b"*");
    assert!(session.wait_for_screen("2 selected", Duration::from_secs(5)));
    session.send(b"a");
    assert!(session.wait_for_screen("Enter/Y approve", Duration::from_secs(5)));
    session.send(b"y");
    let deadline = Instant::now() + Duration::from_secs(8);
    while Instant::now() < deadline {
        if git(&["diff", "--cached", "--", "00-lines.txt"]).is_empty() {
            break;
        }
        session.settle(Duration::from_millis(50));
    }
    assert!(git(&["diff", "--cached", "--", "00-lines.txt"]).is_empty());
    assert_eq!(
        std::fs::read_to_string(root.join("00-lines.txt")).unwrap(),
        "ONE\ntwo\nTHREE\nfour\n"
    );
}

#[test]
fn code_refactors_review_resolved_multi_file_actions_in_real_pty() {
    if std::env::var("GLASS_E2E").ok().as_deref() != Some("1") {
        return;
    }
    let root = workspace_root();
    let _cleanup = TemporaryProjectGuard(root.clone());
    std::fs::create_dir(root.join("src")).unwrap();
    let original = "// unsaved\nfn old() {}\n";
    for path in ["src/main.rs", "src/helper.rs"] {
        std::fs::write(root.join(path), original).unwrap();
    }
    let fixture = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures/fake_lsp_refactors.py");
    let fake = fake_core_binary(&root);
    let mut session = Session::start_with_core_binary(&binary(), &root, 110, 34, Some(&fake));
    session.wait_for_agent_surface();
    send_alt_digit(&mut session, b'2');
    assert!(session.wait_for_screen("FILES", Duration::from_secs(8)));
    for path in ["src/helper.rs", "src/main.rs"] {
        session.send_slowly(
            format!(":open {path}\r").as_bytes(),
            Duration::from_millis(15),
        );
        assert!(
            session.wait_for_screen("EDITOR", Duration::from_secs(8)),
            "{}",
            session.output_tail()
        );
        session.send(b"\x1b");
        assert!(session.wait_for_screen("FILES", Duration::from_secs(5)));
    }
    session.send_slowly(
        format!(
            ":lsp start fixture python3 {} --cursor\r",
            fixture.display()
        )
        .as_bytes(),
        Duration::from_millis(10),
    );
    assert!(
        session.wait_for_screen("Enter/Y approve", Duration::from_secs(8)),
        "{}",
        session.output_tail()
    );
    session.send(b"y");
    assert!(session.wait_for_screen("Completed glass.lsp.start", Duration::from_secs(10)));
    session.send_slowly(b":lsp actions\r", Duration::from_millis(20));
    assert!(
        session.wait_for_screen("REFACTOR ACTIONS", Duration::from_secs(8)),
        "{}",
        session.output_tail()
    );
    assert!(session.wait_for_screen("Extract shared helper", Duration::from_secs(5)));
    assert!(session.wait_for_screen("Organize imports", Duration::from_secs(5)));
    let screen = session.terminal.screen().contents();
    for excluded in ["Command action", "Disabled action", "Stale action"] {
        assert!(!screen.contains(excluded));
    }
    session.send(b"\x1b[B\r");
    assert!(
        session.wait_for_screen("REFACTOR PREVIEW", Duration::from_secs(8)),
        "{}",
        session.output_tail()
    );
    assert!(session.wait_for_screen("fn extracted()", Duration::from_secs(5)));
    session.send(b"\x1b[C");
    assert!(session.wait_for_screen("2/2", Duration::from_secs(5)));
    capture_pty_frame("refactor-preview", 110, 34, &session.buffer);
    assert_eq!(
        std::fs::read_to_string(root.join("src/main.rs")).unwrap(),
        original
    );
    assert_eq!(
        std::fs::read_to_string(root.join("src/helper.rs")).unwrap(),
        original
    );
    session.send(b"a");
    assert!(
        session.wait_for_screen("Applied refactor in 2", Duration::from_secs(8)),
        "{}",
        session.output_tail()
    );
    assert_eq!(
        std::fs::read_to_string(root.join("src/main.rs")).unwrap(),
        original
    );
    assert_eq!(
        std::fs::read_to_string(root.join("src/helper.rs")).unwrap(),
        original
    );
}

#[test]
fn code_completion_selects_candidates_and_visits_snippet_fields_in_real_pty() {
    if std::env::var("GLASS_E2E").ok().as_deref() != Some("1") {
        return;
    }
    let root = workspace_root();
    let _cleanup = TemporaryProjectGuard(root.clone());
    std::fs::write(root.join("00-assist.rs"), "fo").unwrap();
    let fake = fake_core_binary(&root);
    let fixture =
        std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/fake_lsp_assist.py");
    let mut session = Session::start_with_core_binary(&binary(), &root, 100, 30, Some(&fake));
    session.wait_for_agent_surface();
    send_alt_digit(&mut session, b'2');
    assert!(session.wait_for_screen("FILES", Duration::from_secs(8)));
    session.send_slowly(
        format!(":lsp start fixture python3 {}\r", fixture.display()).as_bytes(),
        Duration::from_millis(10),
    );
    assert!(session.wait_for_screen("Enter/Y approve", Duration::from_secs(8)));
    session.send(b"y");
    assert!(session.wait_for_screen("Completed glass.lsp.start", Duration::from_secs(8)));
    session.send_slowly(b":open 00-assist.rs\r", Duration::from_millis(15));
    assert!(session.wait_for_screen("EDITOR", Duration::from_secs(8)));
    session.send(b"\x0b");
    session.send_slowly(b"Complete code\r", Duration::from_millis(20));
    assert!(
        session.wait_for_screen("foo(value)", Duration::from_secs(8)),
        "{}",
        session.output_tail()
    );
    session.send(b"\x1b[B");
    assert!(session.wait_for_screen("Call foo with a value", Duration::from_secs(5)));
    capture_pty_frame("completion-picker", 100, 30, &session.buffer);
    session.send(b"\r");
    assert!(
        session.wait_for_screen("Completion applied", Duration::from_secs(8)),
        "{}",
        session.output_tail()
    );
    session.send(b"\x1b[200~42\x1b[201~\t");
    assert!(
        session.wait_for_screen("foo(42)", Duration::from_secs(5)),
        "{}",
        session.output_tail()
    );
    session.send(b"\x13");
    session.settle(Duration::from_millis(500));
    assert_eq!(
        std::fs::read_to_string(root.join("00-assist.rs")).unwrap(),
        "foo(42)"
    );
    session.send(b"\x0b");
    session.send_slowly(b"Signature help\r", Duration::from_millis(20));
    assert!(
        session.wait_for_screen("foo(value: int) -> int", Duration::from_secs(8)),
        "{}",
        session.output_tail()
    );
}

#[test]
fn code_locations_jump_and_return_to_results_in_real_pty() {
    if std::env::var("GLASS_E2E").ok().as_deref() != Some("1") {
        return;
    }
    let root = workspace_root();
    let _cleanup = TemporaryProjectGuard(root.clone());
    std::fs::write(root.join("00-assist.rs"), "foo();\n").unwrap();
    std::fs::write(root.join("helper.rs"), "// helper\nfn foo() {}\n").unwrap();
    let fake = fake_core_binary(&root);
    let fixture =
        std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/fake_lsp_assist.py");
    let mut session = Session::start_with_core_binary(&binary(), &root, 100, 30, Some(&fake));
    session.wait_for_agent_surface();
    send_alt_digit(&mut session, b'2');
    assert!(session.wait_for_screen("FILES", Duration::from_secs(8)));
    session.send_slowly(
        format!(":lsp start fixture python3 {}\r", fixture.display()).as_bytes(),
        Duration::from_millis(10),
    );
    assert!(session.wait_for_screen("Enter/Y approve", Duration::from_secs(8)));
    session.send(b"y");
    assert!(session.wait_for_screen("Completed glass.lsp.start", Duration::from_secs(8)));
    session.send_slowly(b":open 00-assist.rs\r", Duration::from_millis(15));
    assert!(session.wait_for_screen("EDITOR", Duration::from_secs(8)));
    session.send(b"\x0b");
    session.send_slowly(b"Find references\r", Duration::from_millis(20));
    assert!(
        session.wait_for_screen("2:4 · fn foo()", Duration::from_secs(8)),
        "{}",
        session.output_tail()
    );
    assert!(session.terminal.screen().contents().contains("helper.rs"));
    capture_pty_frame("code-locations", 100, 30, &session.buffer);
    session.send(b"\r");
    assert!(session.wait_for_screen("Source opened", Duration::from_secs(8)));
    assert!(session.wait_for_screen("Ln 2 · Col 4", Duration::from_secs(5)));
    session.send(b"\x0b");
    session.send_slowly(b"Code locations\r", Duration::from_millis(20));
    assert!(session.wait_for_screen("2:4 · fn foo()", Duration::from_secs(5)));
    session.send(b"\x1b");
    assert!(session.wait_for_screen("EDITOR", Duration::from_secs(5)));
    session.send(b"\x0b");
    session.send_slowly(b"Find implementations\r", Duration::from_millis(20));
    assert!(session.wait_for_screen("2:4 · fn foo()", Duration::from_secs(8)));
    session.send(b"\x1b");
    session.send(b"\x0b");
    session.send_slowly(b"Hover documentation\r", Duration::from_millis(20));
    assert!(
        session.wait_for_screen("fn foo(value: i32)", Duration::from_secs(8)),
        "{}",
        session.output_tail()
    );
    assert!(
        !session
            .terminal
            .screen()
            .contents()
            .contains("\"contents\"")
    );
}

#[test]
fn resource_refactor_reviews_and_applies_file_operations_in_real_pty() {
    if std::env::var("GLASS_E2E").ok().as_deref() != Some("1") {
        return;
    }
    let root = workspace_root();
    let _cleanup = TemporaryProjectGuard(root.clone());
    std::fs::write(root.join("00-main.rs"), "fn main() {}\n").unwrap();
    std::fs::write(root.join("helper.rs"), "obsolete\n").unwrap();
    let fake = fake_core_binary(&root);
    let fixture = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures/fake_lsp_resources.py");
    let mut session = Session::start_with_core_binary(&binary(), &root, 110, 34, Some(&fake));
    session.wait_for_agent_surface();
    send_alt_digit(&mut session, b'2');
    assert!(session.wait_for_screen("FILES", Duration::from_secs(8)));
    session.send_slowly(
        format!(":lsp start fixture python3 {}\r", fixture.display()).as_bytes(),
        Duration::from_millis(10),
    );
    assert!(session.wait_for_screen("Enter/Y approve", Duration::from_secs(8)));
    session.send(b"y");
    assert!(session.wait_for_screen("Completed glass.lsp.start", Duration::from_secs(8)));
    session.send_slowly(b":open 00-main.rs\r", Duration::from_millis(15));
    assert!(session.wait_for_screen("EDITOR", Duration::from_secs(8)));
    session.send(b"\x0b");
    session.send_slowly(b"Refactor selected code\r", Duration::from_millis(20));
    assert!(
        session.wait_for_screen(
            "Move source and update related files",
            Duration::from_secs(8)
        ),
        "{}",
        session.output_tail()
    );
    session.send(b"\r");
    assert!(
        session.wait_for_screen(
            "Apply writes reviewed file operations",
            Duration::from_secs(8)
        ),
        "{}",
        session.output_tail()
    );
    assert!(root.join("00-main.rs").exists());
    assert!(!root.join("renamed.rs").exists());
    session.send(b"\x1b[C\x1b[C\x1b[C");
    capture_pty_frame("resource-refactor", 110, 34, &session.buffer);
    session.send(b"a");
    assert!(
        session.wait_for_screen("Applied file refactor", Duration::from_secs(10)),
        "{}",
        session.output_tail()
    );
    assert!(!root.join("00-main.rs").exists());
    assert!(!root.join("helper.rs").exists());
    assert_eq!(
        std::fs::read_to_string(root.join("renamed.rs")).unwrap(),
        "// moved\nfn main() {}\n"
    );
    assert!(root.join("new_helper.rs").exists());
}

#[test]
fn reflog_workbench_recovers_branches_and_resets_reviewed_commits_in_real_pty() {
    if std::env::var("GLASS_E2E").ok().as_deref() != Some("1") {
        return;
    }
    let root = git_workspace_root();
    let _cleanup = TemporaryProjectGuard(root.clone());
    let git = |args: &[&str]| {
        let result = Command::new("git")
            .current_dir(&root)
            .args(args)
            .output()
            .unwrap();
        assert!(
            result.status.success(),
            "{}",
            String::from_utf8_lossy(&result.stderr)
        );
        String::from_utf8(result.stdout).unwrap()
    };
    git(&["restore", "."]);
    std::fs::write(root.join("one.txt"), "one").unwrap();
    git(&["add", "one.txt"]);
    git(&["commit", "-qm", "one"]);
    let target = git(&["rev-parse", "HEAD"]);
    std::fs::write(root.join("two.txt"), "two").unwrap();
    git(&["add", "two.txt"]);
    git(&["commit", "-qm", "two"]);
    let head = git(&["rev-parse", "HEAD"]);
    let fake = fake_core_binary(&root);
    let mut session = Session::start_with_core_binary(&binary(), &root, 110, 34, Some(&fake));
    session.wait_for_agent_surface();
    send_alt_digit(&mut session, b'5');
    session.send(b"\x0b");
    session.send_slowly(b"Reflog recovery\r", Duration::from_millis(20));
    assert!(
        session.wait_for_screen("HEAD@{0}", Duration::from_secs(8)),
        "{}",
        session.output_tail()
    );
    session.send(b"b\x15");
    session.send(b"rescued\r");
    assert!(session.wait_for_screen("y confirm", Duration::from_secs(5)));
    session.send(b"y");
    assert!(session.wait_for_screen("Recovered", Duration::from_secs(8)));
    assert_eq!(git(&["rev-parse", "rescued"]), head);
    session.settle(Duration::from_millis(300));
    session.send(b"j\r");
    assert!(
        session.wait_for_screen("Undo ref:", Duration::from_secs(8)),
        "{}",
        session.output_tail()
    );
    session.send(b"h");
    capture_pty_frame("reflog-reset", 110, 34, &session.buffer);
    session.send(b"\r");
    assert!(session.wait_for_screen("Apply hard reset", Duration::from_secs(5)));
    session.send(b"y");
    assert!(
        session.wait_for_screen("hard reset completed", Duration::from_secs(8)),
        "{}",
        session.output_tail()
    );
    assert_eq!(git(&["rev-parse", "HEAD"]), target);
    assert_eq!(
        git(&["rev-parse", &format!("refs/glass/undo/{}", head.trim())]),
        head
    );
    assert!(!root.join("two.txt").exists());
}

#[test]
fn repository_manager_manages_tags_remotes_and_bisect_in_real_pty() {
    if std::env::var("GLASS_E2E").ok().as_deref() != Some("1") {
        return;
    }
    let root = git_workspace_root();
    let _cleanup = TemporaryProjectGuard(root.clone());
    let git = |args: &[&str]| {
        let r = Command::new("git")
            .current_dir(&root)
            .args(args)
            .output()
            .unwrap();
        assert!(r.status.success(), "{}", String::from_utf8_lossy(&r.stderr));
        String::from_utf8(r.stdout).unwrap()
    };
    git(&["restore", "."]);
    let good = git(&["rev-parse", "HEAD"]);
    for i in 0..3 {
        std::fs::write(root.join("bisect.txt"), i.to_string()).unwrap();
        git(&["add", "bisect.txt"]);
        git(&["commit", "-qm", &format!("step {i}")]);
    }
    let head = git(&["rev-parse", "HEAD"]);
    let fake = fake_core_binary(&root);
    let mut session = Session::start_with_core_binary(&binary(), &root, 110, 34, Some(&fake));
    session.wait_for_agent_surface();
    send_alt_digit(&mut session, b'5');
    session.send(b"\x0b");
    session.send_slowly(b"Repository management\r", Duration::from_millis(20));
    assert!(
        session.wait_for_screen("[Branches]", Duration::from_secs(8)),
        "{}",
        session.output_tail()
    );
    assert!(session.wait_for_screen(
        &format!("› {}", git(&["rev-parse", "--abbrev-ref", "HEAD"]).trim()),
        Duration::from_secs(12)
    ));
    session.send(b"\tnv-pty\r");
    assert!(
        session.wait_for_screen("Create local lightweight tag v-pty", Duration::from_secs(8)),
        "{}",
        session.output_tail()
    );
    capture_pty_frame("repository-tag", 110, 34, &session.buffer);
    session.send(b"y");
    assert!(session.wait_for_screen("Repository action completed", Duration::from_secs(8)));
    assert_eq!(git(&["rev-parse", "v-pty"]), head);
    assert!(session.wait_for_screen("› v-pty", Duration::from_secs(12)));
    session.send(b"d");
    assert!(session.wait_for_screen("Delete local tag v-pty", Duration::from_secs(8)));
    session.send(b"y");
    assert!(session.wait_for_screen("Deleted tag", Duration::from_secs(8)));
    assert!(session.wait_for_screen("No entries in this section", Duration::from_secs(12)));
    session.send(b"\tnlocal\t/tmp/fixture-local-repo\r");
    assert!(session.wait_for_screen("Add remote local", Duration::from_secs(8)));
    session.send(b"y");
    assert!(session.wait_for_screen("Repository action completed", Duration::from_secs(8)));
    assert!(git(&["remote"]).contains("local"));
    assert!(session.wait_for_screen("› local", Duration::from_secs(12)));
    session.send(b"\tn\t");
    session.send(good.trim().as_bytes());
    session.send(b"\r");
    assert!(
        session.wait_for_screen("Start bisect:", Duration::from_secs(8)),
        "{}",
        session.output_tail()
    );
    session.send(b"y");
    assert!(
        session.wait_for_screen("Bisecting:", Duration::from_secs(8)),
        "{}",
        session.output_tail()
    );
    capture_pty_frame("repository-bisect", 110, 34, &session.buffer);
    assert!(session.wait_for_screen("git bisect start", Duration::from_secs(12)));
    session.send(b"x");
    assert!(session.wait_for_screen("Finish bisect and restore", Duration::from_secs(8)));
    session.send(b"y");
    assert!(session.wait_for_screen("No entries in this section", Duration::from_secs(12)));
    assert_eq!(git(&["rev-parse", "HEAD"]), head);
}

#[test]
fn pull_request_workbench_navigates_reviews_and_rejects_stale_feedback_in_real_pty() {
    use std::os::unix::fs::PermissionsExt;
    if std::env::var("GLASS_E2E").ok().as_deref() != Some("1") {
        return;
    }
    let root = git_workspace_root();
    let _cleanup = TemporaryProjectGuard(root.clone());
    assert!(
        Command::new("git")
            .current_dir(&root)
            .args([
                "remote",
                "add",
                "origin",
                "https://github.com/test-owner/test-repo.git"
            ])
            .status()
            .unwrap()
            .success()
    );
    let bin_dir = root.join("fake-bin");
    std::fs::create_dir(&bin_dir).unwrap();
    let gh = bin_dir.join("gh");
    std::fs::write(&gh, include_str!("fixtures/fake_gh_review.py")).unwrap();
    std::fs::set_permissions(&gh, std::fs::Permissions::from_mode(0o700)).unwrap();
    let wrapper = root.join("review-glass");
    let real = serde_json::to_string(&binary()).unwrap();
    let path = serde_json::to_string(&bin_dir.to_string_lossy()).unwrap();
    std::fs::write(&wrapper,format!("#!/usr/bin/env python3\nimport os,sys\nenv=dict(os.environ)\nenv['PATH']={path}+os.pathsep+env.get('PATH','')\nos.execve({real},[{real}]+sys.argv[1:],env)\n")).unwrap();
    std::fs::set_permissions(&wrapper, std::fs::Permissions::from_mode(0o700)).unwrap();
    let fake = fake_core_binary(&root);
    let mut session =
        Session::start_with_core_binary(wrapper.to_str().unwrap(), &root, 110, 34, Some(&fake));
    session.wait_for_agent_surface();
    send_alt_digit(&mut session, b'5');
    session.send(b"\x0b");
    session.send_slowly(b"Pull request workbench\r", Duration::from_millis(20));
    assert!(
        session.wait_for_screen("#7 [READY] Native review fixture", Duration::from_secs(12)),
        "{}",
        session.output_tail()
    );
    session.send(b"\r");
    assert!(
        session.wait_for_screen("[Summary]", Duration::from_secs(12)),
        "{}",
        session.output_tail()
    );
    capture_pty_frame("pr-summary", 110, 34, &session.buffer);
    session.send(b"f");
    assert!(session.wait_for_screen("File page 1", Duration::from_secs(5)));
    session.send(b"n");
    assert!(
        session.wait_for_screen("last.rs", Duration::from_secs(12)),
        "{}",
        session.output_tail()
    );
    session.send(b"p");
    assert!(session.wait_for_screen("generated/0.rs", Duration::from_secs(12)));
    session.send(b"\r");
    assert!(session.wait_for_screen("new value", Duration::from_secs(5)));
    session.send(b"jjc");
    session.send_slowly(b"Inline fixture feedback", Duration::from_millis(12));
    session.send(b"\x13");
    assert!(
        session.wait_for_screen("y confirm", Duration::from_secs(5)),
        "{}",
        session.output_tail()
    );
    let requests = || -> Vec<serde_json::Value> {
        std::fs::read_to_string(root.join(".fake-gh-requests"))
            .unwrap()
            .lines()
            .map(|l| serde_json::from_str(l).unwrap())
            .collect()
    };
    let posted = || {
        requests()
            .into_iter()
            .filter(|a| a.as_array().unwrap().iter().any(|s| s == "POST"))
            .count()
    };
    assert_eq!(posted(), 0);
    capture_pty_frame("pr-comment-preview", 110, 34, &session.buffer);
    session.send(b"y");
    assert!(session.wait_for_screen("Comment queued locally", Duration::from_secs(5)));
    assert_eq!(posted(), 0);
    session.send(b"C");
    session.send_slowly(b"Batched review summary", Duration::from_millis(10));
    session.send(b"\x13");
    assert!(session.wait_for_screen("Submit COMMENT review", Duration::from_secs(5)));
    session.send(b"y");
    assert!(
        session.wait_for_screen("Review feedback published", Duration::from_secs(12)),
        "{}",
        session.output_tail()
    );
    assert!(session.wait_for_screen("new value", Duration::from_secs(12)));
    assert!(session.wait_for_screen_without("Loading GitHub data", Duration::from_secs(15)));
    assert_eq!(posted(), 1);
    let payload = std::fs::read_to_string(root.join(".fake-gh-review-payloads")).unwrap();
    let payload: serde_json::Value = serde_json::from_str(payload.lines().next().unwrap()).unwrap();
    assert_eq!(payload["comments"][0]["line"], 1);
    assert_eq!(payload["comments"][0]["side"], "RIGHT");
    assert_eq!(payload["commit_id"], "a".repeat(40));
    session.send(b"t");
    assert!(
        session.wait_for_screen("Please explain this line", Duration::from_secs(8)),
        "{}",
        session.output_tail()
    );
    session.send(b"\r");
    assert!(session.wait_for_screen("Second paragraph", Duration::from_secs(5)));
    session.send(b"m");
    assert!(
        session.wait_for_screen("Additional comment page", Duration::from_secs(12)),
        "{}",
        session.output_tail()
    );
    session.send(b"\r");
    assert!(session.wait_for_screen("thread context", Duration::from_secs(5)));
    capture_pty_frame("pr-thread-diff", 110, 34, &session.buffer);
    session.send(b"tr");
    session.send_slowly(b"Thread reply fixture", Duration::from_millis(10));
    session.send(b"\x13");
    assert!(session.wait_for_screen("y confirm", Duration::from_secs(5)));
    session.send(b"y");
    assert!(
        session.wait_for_screen("j/k thread", Duration::from_secs(15)),
        "{}",
        session.output_tail()
    );
    assert_eq!(posted(), 2);
    session.send(b"tx");
    assert!(session.wait_for_screen("Resolve thread thread-1", Duration::from_secs(5)));
    session.send(b"y");
    assert!(
        session.wait_for_screen("j/k thread", Duration::from_secs(15)),
        "{}",
        session.output_tail()
    );
    assert!(root.join(".fake-gh-resolved").exists());
    session.send(b"A");
    session.send_slowly(b"Approval fixture", Duration::from_millis(10));
    session.send(b"\x13");
    assert!(session.wait_for_screen("Submit APPROVE review", Duration::from_secs(5)));
    session.send(b"y");
    assert!(
        session.wait_for_screen("j/k thread", Duration::from_secs(15)),
        "{}",
        session.output_tail()
    );
    assert_eq!(posted(), 3);
    session.send(b"C");
    session.send_slowly(b"Keep draft when PR changes", Duration::from_millis(10));
    session.send(b"\x13");
    assert!(session.wait_for_screen("y confirm", Duration::from_secs(5)));
    std::fs::write(root.join(".fake-gh-head"), "b".repeat(40)).unwrap();
    session.send(b"y");
    assert!(
        session.wait_for_screen("PR head or state changed", Duration::from_secs(12)),
        "{}",
        session.output_tail()
    );
    assert_eq!(posted(), 3);
    assert!(session.wait_for_screen("Keep draft when PR changes", Duration::from_secs(2)));
    session.set_window(58, 24);
    session.settle(Duration::from_millis(500));
    capture_pty_frame("pr-stale-draft-phone", 58, 24, &session.buffer);
}

#[test]
fn split_editors_preserve_files_positions_and_restore_after_restart_in_real_pty() {
    if std::env::var("GLASS_E2E").ok().as_deref() != Some("1") {
        return;
    }
    let root = workspace_root();
    let _cleanup = TemporaryProjectGuard(root.clone());
    std::fs::write(root.join("left.rs"), "left file\nsecond\nthird\n").unwrap();
    std::fs::write(root.join("right.rs"), "right file\nother\n").unwrap();
    let fake = fake_core_binary(&root);
    let mut session = Session::start_with_core_binary(&binary(), &root, 124, 36, Some(&fake));
    session.wait_for_agent_surface();
    send_alt_digit(&mut session, b'2');
    session.send_slowly(b":open left.rs\r", Duration::from_millis(15));
    assert!(session.wait_for_screen("EDITOR", Duration::from_secs(10)));
    session.send(b"\x0b");
    session.send_slowly(b"Split editor\r", Duration::from_millis(15));
    assert!(
        session.wait_for_screen("PANE 2", Duration::from_secs(6)),
        "{}",
        session.output_tail()
    );
    session.send(b"\x0b");
    session.send_slowly(b"Focus other editor\r", Duration::from_millis(15));
    assert!(
        session.wait_for_screen("EDIT 2 ", Duration::from_secs(6)),
        "{}",
        session.output_tail()
    );
    session.send(b"\x0b");
    session.send_slowly(b"open right.rs\r", Duration::from_millis(15));
    assert!(
        session.wait_for_screen("right file", Duration::from_secs(8)),
        "{}",
        session.output_tail()
    );
    session.send(b"\x0b");
    session.send_slowly(b"Focus other editor\r", Duration::from_millis(15));
    assert!(
        session.wait_for_screen("EDIT 1 ", Duration::from_secs(6)),
        "{}",
        session.output_tail()
    );
    session.send(b"\x1b[B");
    assert!(
        session.wait_for_screen("▶   2", Duration::from_secs(6)),
        "{}",
        session.output_tail()
    );
    session.settle(Duration::from_millis(800));
    capture_pty_frame("split-code-editors", 124, 36, &session.buffer);
    session.kill();
    let mut reopened = Session::start_with_core_binary(&binary(), &root, 124, 36, Some(&fake));
    reopened.wait_for_agent_surface();
    send_alt_digit(&mut reopened, b'2');
    reopened.send(b"i");
    assert!(
        reopened.wait_for_screen("EDIT 1 ", Duration::from_secs(8)),
        "{}",
        reopened.output_tail()
    );
    assert!(
        reopened.wait_for_screen("▶   2", Duration::from_secs(6)),
        "{}",
        reopened.output_tail()
    );
    assert!(reopened.wait_for_screen("right file", Duration::from_secs(6)));
}

#[test]
fn pr_review_drafts_survive_restart_and_batch_comments_without_automatic_retry_in_real_pty() {
    use std::os::unix::fs::PermissionsExt;
    if std::env::var("GLASS_E2E").ok().as_deref() != Some("1") {
        return;
    }
    let root = git_workspace_root();
    let _cleanup = TemporaryProjectGuard(root.clone());
    assert!(
        Command::new("git")
            .current_dir(&root)
            .args([
                "remote",
                "add",
                "origin",
                "https://github.com/test-owner/test-repo.git"
            ])
            .status()
            .unwrap()
            .success()
    );
    let directory = root.join("fake-bin");
    std::fs::create_dir(&directory).unwrap();
    let gh = directory.join("gh");
    std::fs::write(&gh, include_str!("fixtures/fake_gh_review.py")).unwrap();
    std::fs::set_permissions(&gh, std::fs::Permissions::from_mode(0o700)).unwrap();
    let wrapper = root.join("review-glass");
    let real = serde_json::to_string(&binary()).unwrap();
    let path = serde_json::to_string(&directory.to_string_lossy()).unwrap();
    std::fs::write(&wrapper,format!("#!/usr/bin/env python3\nimport os,sys\nenv=dict(os.environ)\nenv['PATH']={path}+os.pathsep+env.get('PATH','')\nos.execve({real},[{real}]+sys.argv[1:],env)\n")).unwrap();
    std::fs::set_permissions(&wrapper, std::fs::Permissions::from_mode(0o700)).unwrap();
    let fake = fake_core_binary(&root);
    let open = |session: &mut Session| {
        session.wait_for_agent_surface();
        send_alt_digit(session, b'5');
        session.send(b"\x0b");
        session.send_slowly(b"Pull request workbench\r", Duration::from_millis(15));
        assert!(
            session.wait_for_screen("#7 [READY] Native review fixture", Duration::from_secs(15)),
            "{}",
            session.output_tail()
        );
        session.send(b"\r");
        assert!(
            session.wait_for_screen("[Summary]", Duration::from_secs(15)),
            "{}",
            session.output_tail()
        );
    };
    let mut session =
        Session::start_with_core_binary(wrapper.to_str().unwrap(), &root, 110, 34, Some(&fake));
    open(&mut session);
    session.send(b"f\r");
    assert!(session.wait_for_screen("new value", Duration::from_secs(5)));
    session.send(b"jjc");
    session.send_slowly(b"First pending comment", Duration::from_millis(10));
    assert!(
        session.wait_for_screen("First pending comment", Duration::from_secs(8)),
        "{}",
        session.output_tail()
    );
    session.send(b"\x13");
    assert!(
        session.wait_for_screen("Queue this comment locally", Duration::from_secs(5)),
        "{}",
        session.output_tail()
    );
    session.send(b"y");
    assert!(session.wait_for_screen("Comment queued locally", Duration::from_secs(5)));
    session.send(b"jc");
    session.send_slowly(b"Second pending comment", Duration::from_millis(10));
    assert!(
        session.wait_for_screen("Second pending comment", Duration::from_secs(8)),
        "{}",
        session.output_tail()
    );
    session.send(b"\x13");
    assert!(
        session.wait_for_screen("Queue this comment locally", Duration::from_secs(5)),
        "{}",
        session.output_tail()
    );
    session.send(b"y");
    assert!(session.wait_for_screen("2 pending", Duration::from_secs(5)));
    session.send(b"C");
    session.send_slowly(b"Restored review summary", Duration::from_millis(10));
    assert!(
        session.wait_for_screen("Restored review summary", Duration::from_secs(8)),
        "{}",
        session.output_tail()
    );
    session.settle(Duration::from_millis(800));
    session.kill();
    let mut session =
        Session::start_with_core_binary(wrapper.to_str().unwrap(), &root, 110, 34, Some(&fake));
    open(&mut session);
    assert!(
        session.wait_for_screen("Restored review summary", Duration::from_secs(8)),
        "{}",
        session.output_tail()
    );
    session.send(b"\x1b");
    session.send(b"v");
    assert!(
        session.wait_for_screen("2 pending inline comments", Duration::from_secs(6)),
        "{}",
        session.output_tail()
    );
    capture_pty_frame("pending-pr-review", 110, 34, &session.buffer);
    session.send(b"E\x13");
    assert!(session.wait_for_screen("Submit COMMENT review", Duration::from_secs(5)));
    std::fs::write(root.join(".fake-gh-fail-review"), "").unwrap();
    session.send(b"y");
    assert!(
        session.wait_for_screen("outcome uncertain", Duration::from_secs(15)),
        "{}",
        session.output_tail()
    );
    session.settle(Duration::from_millis(600));
    let payloads = std::fs::read_to_string(root.join(".fake-gh-review-payloads")).unwrap();
    assert_eq!(payloads.lines().count(), 1);
    let payload: serde_json::Value =
        serde_json::from_str(payloads.lines().next().unwrap()).unwrap();
    assert_eq!(payload["comments"].as_array().unwrap().len(), 2);
    session.kill();
    let mut session =
        Session::start_with_core_binary(wrapper.to_str().unwrap(), &root, 58, 24, Some(&fake));
    open(&mut session);
    assert!(session.wait_for_screen("Restored review summary", Duration::from_secs(8)));
    session.send(b"\x1b");
    session.send(b"v");
    assert!(
        session.wait_for_screen("UNCERTAIN", Duration::from_secs(6)),
        "{}",
        session.output_tail()
    );
    capture_pty_frame("pending-pr-uncertain-phone", 58, 24, &session.buffer);
    assert_eq!(
        std::fs::read_to_string(root.join(".fake-gh-review-payloads"))
            .unwrap()
            .lines()
            .count(),
        1
    );
}

#[test]
fn code_hierarchy_expands_cycles_and_restores_after_source_navigation_in_real_pty() {
    if std::env::var("GLASS_E2E").ok().as_deref() != Some("1") {
        return;
    }
    let root = workspace_root();
    let _cleanup = TemporaryProjectGuard(root.clone());
    std::fs::write(root.join("00-main.rs"), "fn foo() {}\n").unwrap();
    std::fs::write(root.join("helper.rs"), "fn bar() {}\n").unwrap();
    let fake = fake_core_binary(&root);
    let fixture = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures/fake_lsp_hierarchy.py");
    let mut s = Session::start_with_core_binary(&binary(), &root, 110, 34, Some(&fake));
    s.wait_for_agent_surface();
    send_alt_digit(&mut s, b'2');
    s.send_slowly(
        format!(":lsp start fixture python3 {}\r", fixture.display()).as_bytes(),
        Duration::from_millis(10),
    );
    assert!(
        s.wait_for_screen("Enter/Y approve", Duration::from_secs(10)),
        "{}",
        s.output_tail()
    );
    s.send(b"y");
    assert!(s.wait_for_screen("Completed glass.lsp.start", Duration::from_secs(10)));
    s.send_slowly(b":open 00-main.rs\r", Duration::from_millis(15));
    assert!(s.wait_for_screen("EDITOR", Duration::from_secs(8)));
    s.send(b"\x0b");
    s.send_slowly(b"Call hierarchy\r", Duration::from_millis(15));
    assert!(
        s.wait_for_screen("root_symbol", Duration::from_secs(10)),
        "{}",
        s.output_tail()
    );
    s.send(b"l");
    assert!(s.wait_for_screen("helper_symbol", Duration::from_secs(10)));
    s.send(b"jl");
    assert!(
        s.wait_for_screen("recursive edges omitted", Duration::from_secs(10)),
        "{}",
        s.output_tail()
    );
    capture_pty_frame("call-hierarchy", 110, 34, &s.buffer);
    s.send(b"\r");
    assert!(s.wait_for_screen("helper.rs", Duration::from_secs(8)));
    s.send(b"\x0b");
    s.send_slowly(b"Restore code hierarchy\r", Duration::from_millis(15));
    assert!(s.wait_for_screen("helper_symbol", Duration::from_secs(8)));
    s.send(b"\x1b");
    s.send(b"\x0b");
    s.send_slowly(b"Type hierarchy\r", Duration::from_millis(15));
    assert!(s.wait_for_screen("Supertypes", Duration::from_secs(8)));
    s.send(b"\tl");
    assert!(s.wait_for_screen("Subtypes", Duration::from_secs(8)));
    assert!(s.wait_for_screen("helper_symbol", Duration::from_secs(8)));
}

#[test]
fn advanced_breakpoints_apply_logpoints_functions_exceptions_and_data_in_real_pty() {
    if std::env::var("GLASS_E2E").ok().as_deref() != Some("1") {
        return;
    }
    let root = workspace_root();
    let _cleanup = TemporaryProjectGuard(root.clone());
    std::fs::write(root.join("00-main.rs"), "fn main() {}\n").unwrap();
    std::fs::write(
        root.join("adapter.py"),
        include_str!("fixtures/fake_dap_advanced.py"),
    )
    .unwrap();
    std::fs::write(root.join("glass.toml"),"[dap.fixture]\ncommand='python3'\nargs=['adapter.py']\nfollow_source=true\n[dap.fixture.launch]\nprogram='fixture'\n").unwrap();
    let fake = fake_core_binary(&root);
    let mut s = Session::start_with_core_binary(&binary(), &root, 110, 34, Some(&fake));
    s.wait_for_agent_surface();
    send_alt_digit(&mut s, b'2');
    s.send_slowly(b":open 00-main.rs\r", Duration::from_millis(15));
    assert!(s.wait_for_screen("EDITOR", Duration::from_secs(10)));
    s.send(b"\x0b");
    s.send_slowly(b"Advanced breakpoints\r", Duration::from_millis(15));
    assert!(s.wait_for_screen("[Logpoints]", Duration::from_secs(8)));
    assert!(s.wait_for_screen("No log message", Duration::from_secs(10)));
    s.send(b"\tnmain\r");
    assert!(
        s.wait_for_screen("Replace function breakpoints", Duration::from_secs(8)),
        "{}",
        s.output_tail()
    );
    s.send(b"y");
    assert!(s.wait_for_screen("Advanced breakpoints saved", Duration::from_secs(8)));
    assert!(s.wait_for_screen("› main", Duration::from_secs(10)));
    s.send(b"\x1b");
    s.send(b"\x0b");
    s.send_slowly(b"Run and Debug\r", Duration::from_millis(15));
    assert!(
        s.wait_for_screen("Debug fixture", Duration::from_secs(10)),
        "{}",
        s.output_tail()
    );
    s.send(b"j\r");
    let deadline = Instant::now() + Duration::from_secs(20);
    loop {
        s.settle(Duration::from_millis(200));
        if s.output_tail().contains("Enter/Y approve") {
            s.send(b"y");
        }
        let launched = std::fs::read_to_string(root.join("advanced-dap.jsonl"))
            .unwrap_or_default()
            .lines()
            .any(|line| {
                serde_json::from_str::<serde_json::Value>(line)
                    .ok()
                    .is_some_and(|request| request["command"] == "configurationDone")
            });
        if launched {
            break;
        }
        assert!(Instant::now() < deadline, "{}", s.output_tail());
    }
    s.settle(Duration::from_secs(2));
    s.send(b"\x0b");
    s.send_slowly(b"Advanced breakpoints\r", Duration::from_millis(15));
    assert!(
        s.wait_for_screen("Stopped adapter fixture", Duration::from_secs(10)),
        "{}",
        s.output_tail()
    );
    assert!(s.wait_for_screen("› main", Duration::from_secs(10)));
    s.send(b"\t\t\t");
    assert!(s.wait_for_screen("[Logpoints]", Duration::from_secs(5)));
    s.send(b"ncount={count}\r");
    assert!(s.wait_for_screen("Set logpoint at", Duration::from_secs(8)));
    s.send(b"y");
    assert!(s.wait_for_screen("Logpoint saved", Duration::from_secs(8)));
    assert!(s.wait_for_screen("count={count}", Duration::from_secs(10)));
    s.send(b"\t\t");
    assert!(s.wait_for_screen("Raised exceptions", Duration::from_secs(8)));
    s.send(b"\r");
    assert!(s.wait_for_screen("Use these exception filters", Duration::from_secs(8)));
    s.send(b"y");
    assert!(s.wait_for_screen("Exception filters saved", Duration::from_secs(8)));
    assert!(s.wait_for_screen("[x] Raised exceptions", Duration::from_secs(10)));
    s.send(b"\tncount\r");
    assert!(
        s.wait_for_screen("fixture value storage", Duration::from_secs(8)),
        "{}",
        s.output_tail()
    );
    capture_pty_frame("data-breakpoint-preview", 110, 34, &s.buffer);
    s.send(b"y");
    assert!(s.wait_for_screen("Data breakpoints updated", Duration::from_secs(8)));
    let receipts = std::fs::read_to_string(root.join("advanced-dap.jsonl")).unwrap();
    assert!(receipts.contains("setFunctionBreakpoints"));
    assert!(receipts.contains("setExceptionBreakpoints"));
    assert!(receipts.contains("setDataBreakpoints"));
    assert!(receipts.contains("count={count}"));
}

#[test]
fn project_snippets_link_mirrors_nested_fields_and_transforms_in_real_pty() {
    if std::env::var("GLASS_E2E").ok().as_deref() != Some("1") {
        return;
    }
    let root = workspace_root();
    let _cleanup = TemporaryProjectGuard(root.clone());
    std::fs::write(root.join("00-main.rs"), "fu").unwrap();
    std::fs::create_dir_all(root.join(".glass")).unwrap();
    std::fs::write(root.join(".glass/snippets.json"),r#"{"Linked":{"prefix":"fun","scope":"rust","body":"let ${1:name} = \"$1 ${1/(.*)/${1:/upcase}/}\"; ${2:${3:inner}}$0"}}"#).unwrap();
    let fake = fake_core_binary(&root);
    let mut s = Session::start_with_core_binary(&binary(), &root, 110, 34, Some(&fake));
    s.wait_for_agent_surface();
    send_alt_digit(&mut s, b'2');
    s.send_slowly(b":open 00-main.rs\r", Duration::from_millis(15));
    assert!(s.wait_for_screen("EDITOR", Duration::from_secs(10)));
    s.send(b"i");
    assert!(
        s.wait_for_screen("INSERT", Duration::from_secs(8)),
        "{}",
        s.output_tail()
    );
    s.send(b"\x1b[C\x1b[C");
    assert!(
        s.wait_for_screen("Col 3", Duration::from_secs(5)),
        "{}",
        s.output_tail()
    );
    s.send(b"\x0b");
    s.send_slowly(b"Insert project snippet\r", Duration::from_millis(15));
    assert!(
        s.wait_for_screen("fun · Linked", Duration::from_secs(10)),
        "{}",
        s.output_tail()
    );
    s.send(b"\r");
    assert!(s.wait_for_screen("Completion applied", Duration::from_secs(10)));
    s.send(b"\x1b[200~value\x1b[201~");
    assert!(
        s.wait_for_screen("value VALUE", Duration::from_secs(8)),
        "{}",
        s.output_tail()
    );
    s.send(b"\t\t");
    s.send(b"\x1b[200~nested\x1b[201~\t\x13");
    s.settle(Duration::from_secs(1));
    capture_pty_frame("linked-project-snippet", 110, 34, &s.buffer);
    assert_eq!(
        std::fs::read_to_string(root.join("00-main.rs")).unwrap(),
        "let value = \"value VALUE\"; nested"
    );
}

#[test]
fn repository_assets_review_submodule_checkout_missing_objects_and_lfs_patterns_in_real_pty() {
    if std::env::var("GLASS_E2E").ok().as_deref() != Some("1") {
        return;
    }
    if !Command::new("git")
        .args(["lfs", "version"])
        .output()
        .is_ok_and(|r| r.status.success())
    {
        return;
    }
    let root = git_workspace_root();
    let _cleanup = TemporaryProjectGuard(root.clone());
    let child = root.join("deps/lib");
    std::fs::create_dir_all(&child).unwrap();
    let git = |dir: &std::path::Path, args: &[&str]| {
        let r = Command::new("git")
            .current_dir(dir)
            .args(args)
            .output()
            .unwrap();
        assert!(r.status.success(), "{}", String::from_utf8_lossy(&r.stderr));
        String::from_utf8(r.stdout).unwrap()
    };
    git(&root, &["restore", "."]);
    git(&child, &["init", "-q"]);
    git(&child, &["config", "user.name", "Test"]);
    git(&child, &["config", "user.email", "test@example.invalid"]);
    std::fs::write(child.join("a"), "old child").unwrap();
    git(&child, &["add", "a"]);
    git(&child, &["commit", "-qm", "one"]);
    let old = git(&child, &["rev-parse", "HEAD"]);
    std::fs::write(child.join("a"), "new child").unwrap();
    git(&child, &["commit", "-qam", "two"]);
    let target = git(&child, &["rev-parse", "HEAD"]);
    git(&child, &["checkout", "--detach", old.trim()]);
    std::fs::write(
        root.join(".gitmodules"),
        "[submodule \"lib\"]\npath = deps/lib\nurl = https://example.invalid/lib.git\n",
    )
    .unwrap();
    std::fs::write(
        root.join(".gitattributes"),
        "*.bin filter=lfs diff=lfs merge=lfs -text\n",
    )
    .unwrap();
    std::fs::write(
        root.join("missing.bin"),
        format!(
            "version https://git-lfs.github.com/spec/v1\noid sha256:{}\nsize 16\n",
            "a".repeat(64)
        ),
    )
    .unwrap();
    git(
        &root,
        &[
            "-c",
            "filter.lfs.process=",
            "-c",
            "filter.lfs.clean=",
            "-c",
            "filter.lfs.required=false",
            "add",
            ".gitmodules",
            ".gitattributes",
            "missing.bin",
        ],
    );
    git(
        &root,
        &[
            "update-index",
            "--add",
            "--cacheinfo",
            &format!("160000,{},deps/lib", target.trim()),
        ],
    );
    git(&root, &["commit", "-qm", "asset fixtures"]);
    let fake = fake_core_binary(&root);
    let mut s = Session::start_with_core_binary(&binary(), &root, 110, 34, Some(&fake));
    s.wait_for_agent_surface();
    send_alt_digit(&mut s, b'5');
    s.send(b"\x0b");
    s.send_slowly(b"Submodules and Git LFS\r", Duration::from_millis(15));
    assert!(
        s.wait_for_screen("deps/lib", Duration::from_secs(15)),
        "{}",
        s.output_tail()
    );
    s.send(b"u");
    assert!(
        s.wait_for_screen("Check out recorded commit", Duration::from_secs(12)),
        "{}",
        s.output_tail()
    );
    assert_eq!(
        std::fs::read_to_string(child.join("a")).unwrap(),
        "old child"
    );
    capture_pty_frame("submodule-checkout-review", 110, 34, &s.buffer);
    s.send(b"y");
    assert!(s.wait_for_screen("Repository asset action completed", Duration::from_secs(15)));
    assert_eq!(
        std::fs::read_to_string(child.join("a")).unwrap(),
        "new child"
    );
    assert!(
        s.wait_for_screen(
            &format!("HEAD {}", &target.trim()[..12]),
            Duration::from_secs(15)
        ),
        "{}",
        s.output_tail()
    );
    assert!(s.wait_for_screen_without("Loading repository assets", Duration::from_secs(15)));
    s.send(b"\t");
    assert!(
        s.wait_for_screen("OBJECT MISSING", Duration::from_secs(10)),
        "{}",
        s.output_tail()
    );
    s.send(b"c");
    assert!(s.wait_for_screen("Download this LFS object", Duration::from_secs(10)));
    s.send(b"\t");
    assert!(s.wait_for_screen("[LFS patterns]", Duration::from_secs(8)));
    s.send(b"n*.asset\r");
    assert!(
        s.wait_for_screen("Track LFS pattern *.asset", Duration::from_secs(12)),
        "{}",
        s.output_tail()
    );
    assert!(
        !std::fs::read_to_string(root.join(".gitattributes"))
            .unwrap()
            .contains("*.asset")
    );
    capture_pty_frame("lfs-pattern-review", 110, 34, &s.buffer);
    s.send(b"y");
    assert!(s.wait_for_screen("Repository asset action completed", Duration::from_secs(12)));
    assert!(
        std::fs::read_to_string(root.join(".gitattributes"))
            .unwrap()
            .contains("*.asset filter=lfs")
    );
}

#[test]
fn unsaved_editor_journal_survives_process_death_and_preserves_changed_disk_in_real_pty() {
    if std::env::var("GLASS_E2E").ok().as_deref() != Some("1") {
        return;
    }
    let root = workspace_root();
    let _cleanup = TemporaryProjectGuard(root.clone());
    std::fs::write(root.join("00-recovery.rs"), "base").unwrap();
    let fake = fake_core_binary(&root);
    let mut s = Session::start_with_core_binary(&binary(), &root, 110, 34, Some(&fake));
    s.wait_for_agent_surface();
    send_alt_digit(&mut s, b'2');
    s.send_slowly(b":open 00-recovery.rs\r", Duration::from_millis(15));
    assert!(
        s.wait_for_screen("EDITOR", Duration::from_secs(10)),
        "{}",
        s.output_tail()
    );
    s.send(b"i");
    assert!(s.wait_for_screen("INSERT", Duration::from_secs(5)));
    s.send(b"\x1b[200~my unsaved \x1b[201~");
    assert!(
        s.wait_for_screen("my unsaved base", Duration::from_secs(8)),
        "{}",
        s.output_tail()
    );
    s.settle(Duration::from_secs(1));
    s.kill();
    std::fs::write(root.join("00-recovery.rs"), "external changes").unwrap();
    let mut s = Session::start_with_core_binary(&binary(), &root, 110, 34, Some(&fake));
    s.wait_for_agent_surface();
    send_alt_digit(&mut s, b'2');
    s.send(b"i");
    assert!(
        s.wait_for_screen("my unsaved base", Duration::from_secs(10)),
        "{}",
        s.output_tail()
    );
    assert!(
        s.wait_for_screen("EXTERNAL CHANGE", Duration::from_secs(8)),
        "{}",
        s.output_tail()
    );
    assert_eq!(
        std::fs::read_to_string(root.join("00-recovery.rs")).unwrap(),
        "external changes"
    );
    capture_pty_frame("recovered-editor-buffer", 110, 34, &s.buffer);
}

#[test]
fn pull_request_lifecycle_reviews_metadata_readiness_reviewers_and_pinned_merges_in_real_pty() {
    use std::os::unix::fs::PermissionsExt;
    if std::env::var("GLASS_E2E").ok().as_deref() != Some("1") {
        return;
    }
    let root = git_workspace_root();
    let _cleanup = TemporaryProjectGuard(root.clone());
    assert!(
        Command::new("git")
            .current_dir(&root)
            .args([
                "remote",
                "add",
                "origin",
                "https://github.com/test-owner/test-repo.git"
            ])
            .status()
            .unwrap()
            .success()
    );
    let directory = root.join("fake-bin");
    std::fs::create_dir(&directory).unwrap();
    std::fs::write(
        directory.join("gh"),
        include_str!("fixtures/fake_gh_lifecycle.py"),
    )
    .unwrap();
    std::fs::write(
        directory.join("base-gh.py"),
        include_str!("fixtures/fake_gh_review.py"),
    )
    .unwrap();
    std::fs::set_permissions(directory.join("gh"), std::fs::Permissions::from_mode(0o700)).unwrap();
    let wrapper = root.join("review-glass");
    let real = serde_json::to_string(&binary()).unwrap();
    let path = serde_json::to_string(&directory.to_string_lossy()).unwrap();
    std::fs::write(&wrapper,format!("#!/usr/bin/env python3\nimport os,sys\nenv=dict(os.environ)\nenv['PATH']={path}+os.pathsep+env.get('PATH','')\nos.execve({real},[{real}]+sys.argv[1:],env)\n")).unwrap();
    std::fs::set_permissions(&wrapper, std::fs::Permissions::from_mode(0o700)).unwrap();
    let fake = fake_core_binary(&root);
    let mut s =
        Session::start_with_core_binary(wrapper.to_str().unwrap(), &root, 110, 34, Some(&fake));
    s.wait_for_agent_surface();
    send_alt_digit(&mut s, b'5');
    s.send(b"\x0b");
    s.send_slowly(b"Pull request workbench\r", Duration::from_millis(15));
    assert!(
        s.wait_for_screen("#7 [READY] Native review fixture", Duration::from_secs(15)),
        "{}",
        s.output_tail()
    );
    s.send(b"\r");
    assert!(s.wait_for_screen("[Summary]", Duration::from_secs(15)));
    s.send(b"Mj\r");
    assert!(
        s.wait_for_screen("Mark this PR ready", Duration::from_secs(10)),
        "{}",
        s.output_tail()
    );
    s.send(b"y");
    assert!(s.wait_for_screen("PR action completed", Duration::from_secs(15)));
    assert!(s.wait_for_screen_without("Loading GitHub data", Duration::from_secs(15)));
    s.send(b"M\r");
    assert!(s.wait_for_screen("Description (paste", Duration::from_secs(5)));
    s.send(b"\x15");
    s.send_slowly(b"Updated title", Duration::from_millis(15));
    s.send(b"\t\x15");
    s.send(b"\x1b[200~New description\x1b[201~\r");
    assert!(
        s.wait_for_screen("Update title: Updated title", Duration::from_secs(10)),
        "{}",
        s.output_tail()
    );
    capture_pty_frame("pr-metadata-preview", 110, 34, &s.buffer);
    let value: serde_json::Value = serde_json::from_str(
        &std::fs::read_to_string(root.join(".fake-gh-lifecycle.json")).unwrap(),
    )
    .unwrap();
    assert_eq!(value["title"], "Native review fixture");
    s.send(b"y");
    assert!(s.wait_for_screen("PR action completed", Duration::from_secs(15)));
    assert!(s.wait_for_screen_without("Loading GitHub data", Duration::from_secs(15)));
    s.send(b"Mjjj\r");
    assert!(s.wait_for_screen("Reviewer logins", Duration::from_secs(5)));
    s.send_slowly(b"alice\r", Duration::from_millis(15));
    assert!(s.wait_for_screen("Request reviews", Duration::from_secs(10)));
    s.send(b"y");
    assert!(s.wait_for_screen("PR action completed", Duration::from_secs(15)));
    assert!(s.wait_for_screen_without("Loading GitHub data", Duration::from_secs(15)));
    for (keys, preview) in [
        (b"Mjjjj\r".as_slice(), "Close this PR without merging"),
        (b"Mjjjjj\r".as_slice(), "Reopen this PR"),
        (b"Mjj\r".as_slice(), "Convert this PR to draft"),
        (b"Mj\r".as_slice(), "Mark this PR ready for review"),
    ] {
        s.send(keys);
        assert!(
            s.wait_for_screen(preview, Duration::from_secs(10)),
            "{}",
            s.output_tail()
        );
        s.send(b"y");
        assert!(s.wait_for_screen("PR action completed", Duration::from_secs(15)));
        assert!(s.wait_for_screen_without("Loading GitHub data", Duration::from_secs(15)));
    }
    std::fs::write(root.join(".fake-gh-blocked"), "").unwrap();
    s.send(b"Mjjjjjjj\r");
    assert!(
        s.wait_for_screen("Merge blocked", Duration::from_secs(10)),
        "{}",
        s.output_tail()
    );
    std::fs::remove_file(root.join(".fake-gh-blocked")).unwrap();
    s.send(b"\r");
    assert!(
        s.wait_for_screen("squash merge this exact head", Duration::from_secs(10)),
        "{}",
        s.output_tail()
    );
    capture_pty_frame("pr-merge-preview", 110, 34, &s.buffer);
    std::fs::write(root.join(".fake-gh-head"), "b".repeat(40)).unwrap();
    s.send(b"y");
    assert!(
        s.wait_for_screen("revisions changed", Duration::from_secs(10)),
        "{}",
        s.output_tail()
    );
    let actions = std::fs::read_to_string(root.join(".fake-gh-actions")).unwrap();
    assert!(!actions.contains("\"method\": \"PUT\""));
    s.send(b"\x1b");
    s.send(b"R");
    assert!(s.wait_for_screen(&"b".repeat(12), Duration::from_secs(15)));
    assert!(s.wait_for_screen_without("Loading GitHub data", Duration::from_secs(15)));
    s.send(b"Mjjjjjjj\r");
    assert!(s.wait_for_screen("squash merge this exact head", Duration::from_secs(10)));
    s.send(b"y");
    assert!(s.wait_for_screen("PR action completed", Duration::from_secs(15)));
    let value: serde_json::Value = serde_json::from_str(
        &std::fs::read_to_string(root.join(".fake-gh-lifecycle.json")).unwrap(),
    )
    .unwrap();
    assert_eq!(value["merged"], true);
    assert_eq!(value["reviewers"]["reviewers"][0], "alice");
    assert!(s.wait_for_screen_without("Loading GitHub data", Duration::from_secs(15)));
    s.send(b"\x1b");
    s.send(b"n");
    assert!(
        s.wait_for_screen("Head branch (publish first)", Duration::from_secs(8)),
        "{}",
        s.output_tail()
    );
    s.send_slowly(
        b"New draft\tDescription\t\x15topic\r",
        Duration::from_millis(15),
    );
    assert!(
        s.wait_for_screen("Create draft PR: New draft", Duration::from_secs(10)),
        "{}",
        s.output_tail()
    );
    s.send(b"y");
    assert!(
        s.wait_for_screen("PR action completed", Duration::from_secs(15)),
        "{}",
        s.output_tail()
    );
    let created: serde_json::Value = serde_json::from_str(
        &std::fs::read_to_string(root.join(".fake-gh-lifecycle.json")).unwrap(),
    )
    .unwrap();
    assert_eq!(created["number"], 8);
    assert_eq!(created["title"], "New draft");
    assert_eq!(created["draft"], true);
}

#[test]
fn configured_save_actions_are_ordered_and_formatter_failure_preserves_text_in_real_pty() {
    if std::env::var("GLASS_E2E").ok().as_deref() != Some("1") {
        return;
    }
    let root = workspace_root();
    let _cleanup = TemporaryProjectGuard(root.clone());
    let original = "use unused;\nfn   demo( ){ }\n";
    std::fs::write(root.join("00-save.rs"), original).unwrap();
    std::fs::write(
        root.join("glass.toml"),
        "[editor.save_actions]\nformat=true\norganize_imports=true\nserver='fixture'\n",
    )
    .unwrap();
    let fixture =
        std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/fake_lsp_save.py");
    let fake = fake_core_binary(&root);
    let mut s = Session::start_with_core_binary(&binary(), &root, 110, 34, Some(&fake));
    s.wait_for_agent_surface();
    send_alt_digit(&mut s, b'2');
    s.send_slowly(
        format!(":lsp start fixture python3 {}\r", fixture.display()).as_bytes(),
        Duration::from_millis(15),
    );
    assert!(
        s.wait_for_screen("Enter/Y approve", Duration::from_secs(15)),
        "{}",
        s.output_tail()
    );
    s.send(b"y");
    assert!(s.wait_for_screen("Completed glass.lsp.start", Duration::from_secs(15)));
    s.send_slowly(b":open 00-save.rs\r", Duration::from_millis(15));
    assert!(s.wait_for_screen("EDITOR", Duration::from_secs(10)));
    s.send(b"i");
    assert!(s.wait_for_screen("INSERT", Duration::from_secs(8)));
    s.send(b"\x1b[200~// unsaved\n\x1b[201~");
    assert!(s.wait_for_screen("// unsaved", Duration::from_secs(5)));
    std::fs::write(root.join(".fake-format-failure"), "").unwrap();
    s.send(b"\x13");
    assert!(
        s.wait_for_screen("Save actions failed", Duration::from_secs(15)),
        "{}",
        s.output_tail()
    );
    assert_eq!(
        std::fs::read_to_string(root.join("00-save.rs")).unwrap(),
        original
    );
    assert!(s.wait_for_screen("use unused;", Duration::from_secs(3)));
    std::fs::remove_file(root.join(".fake-format-failure")).unwrap();
    s.send(b"\x13");
    assert!(
        s.wait_for_screen("configured save actions complete", Duration::from_secs(15)),
        "{}",
        s.output_tail()
    );
    assert_eq!(
        std::fs::read_to_string(root.join("00-save.rs")).unwrap(),
        "// unsaved\nfn demo() {}\n"
    );
    capture_pty_frame("save-actions-complete", 110, 34, &s.buffer);
}

#[test]
fn test_explorer_collects_runs_reruns_failures_and_jumps_to_source_in_real_pty() {
    if std::env::var("GLASS_E2E").ok().as_deref() != Some("1") {
        return;
    }
    let root = workspace_root();
    let _cleanup = TemporaryProjectGuard(root.clone());
    std::fs::remove_file(root.join("Cargo.toml")).unwrap();
    std::fs::write(root.join("pyproject.toml"), "[tool.pytest.ini_options]\n").unwrap();
    std::fs::create_dir_all(root.join("pytest")).unwrap();
    std::fs::write(root.join("pytest/__init__.py"), "").unwrap();
    std::fs::write(
        root.join("pytest/__main__.py"),
        include_str!("fixtures/fake_pytest_explorer.py"),
    )
    .unwrap();
    std::fs::create_dir_all(root.join("tests")).unwrap();
    std::fs::write(
        root.join("tests/test_sample.py"),
        "def test_first():\n    assert True\n\ndef test_second():\n    pass\n",
    )
    .unwrap();
    let fake = fake_core_binary(&root);
    let mut s = Session::start_with_core_binary(&binary(), &root, 110, 34, Some(&fake));
    s.wait_for_agent_surface();
    send_alt_digit(&mut s, b'2');
    s.send(b"\x0b");
    s.send_slowly(b"Test explorer\r", Duration::from_millis(15));
    assert!(
        s.wait_for_screen("pytest", Duration::from_secs(10)),
        "{}",
        s.output_tail()
    );
    s.send(b"\r");
    assert!(
        s.wait_for_screen("test_second[param]", Duration::from_secs(15)),
        "{}",
        s.output_tail()
    );
    s.send(b"jjr");
    assert!(
        s.wait_for_screen("× failed", Duration::from_secs(15)),
        "{}",
        s.output_tail()
    );
    s.send(b"o");
    assert!(
        s.wait_for_screen("fixture assertion details", Duration::from_secs(10)),
        "{}",
        s.output_tail()
    );
    s.send(b"\x1b");
    std::fs::write(root.join(".fake-pass"), "").unwrap();
    s.send(b"f");
    assert!(
        s.wait_for_screen("✓ passed", Duration::from_secs(15)),
        "{}",
        s.output_tail()
    );
    capture_pty_frame("test-explorer-cases", 110, 34, &s.buffer);
    let receipts = std::fs::read_to_string(root.join("test-explorer-requests.jsonl")).unwrap();
    assert!(receipts.contains("--collect-only"));
    assert_eq!(
        receipts
            .lines()
            .filter(|l| l.contains("./tests/test_sample.py::test_first"))
            .count(),
        2
    );
    s.send(b"\r");
    assert!(
        s.wait_for_screen("EDITOR", Duration::from_secs(10)),
        "{}",
        s.output_tail()
    );
    assert!(
        s.wait_for_screen("def test_first", Duration::from_secs(5)),
        "{}",
        s.output_tail()
    );
}

#[test]
fn code_structure_renders_outline_folds_and_semantic_colors_in_real_pty() {
    if std::env::var("GLASS_E2E").ok().as_deref() != Some("1") {
        return;
    }
    let root = workspace_root();
    let _cleanup = TemporaryProjectGuard(root.clone());
    let content = "fn first() {\n    // hidden first body\n    let a = 1;\n}\n\nfn second() {\n    // hidden second body\n    let b = 2;\n}\n";
    std::fs::write(root.join("00-structure.rs"), content).unwrap();
    let fixture = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures/fake_lsp_structure.py");
    let fake = fake_core_binary(&root);
    // Give this color assertion its own terminal environment, even in NO_COLOR CI.
    let launcher = root.join("colored-glass");
    let real = serde_json::to_string(&binary()).unwrap();
    std::fs::write(&launcher,format!("#!/usr/bin/env python3\nimport os,sys\nenv=dict(os.environ)\nenv.pop('NO_COLOR',None)\nenv['TERM']='xterm-256color'\nenv['COLORTERM']='truecolor'\nos.execve({real},[{real}]+sys.argv[1:],env)\n")).unwrap();
    std::fs::set_permissions(&launcher, std::fs::Permissions::from_mode(0o700)).unwrap();
    let mut s =
        Session::start_with_core_binary(launcher.to_str().unwrap(), &root, 110, 34, Some(&fake));
    s.wait_for_agent_surface();
    send_alt_digit(&mut s, b'2');
    s.send_slowly(
        format!(":lsp start fixture python3 {}\r", fixture.display()).as_bytes(),
        Duration::from_millis(15),
    );
    assert!(
        s.wait_for_screen("Enter/Y approve", Duration::from_secs(15)),
        "{}",
        s.output_tail()
    );
    s.send(b"y");
    assert!(s.wait_for_screen("Completed glass.lsp.start", Duration::from_secs(15)));
    s.send_slowly(b":open 00-structure.rs\r", Duration::from_millis(15));
    assert!(s.wait_for_screen("EDITOR", Duration::from_secs(10)));
    s.send(b"\x0b");
    s.send_slowly(b"Symbol outline\r", Duration::from_millis(15));
    assert!(
        s.wait_for_screen("second :6", Duration::from_secs(15)),
        "{}",
        s.output_tail()
    );
    s.send(b"\x1b");
    s.send(b"\x0b");
    s.send_slowly(b"Fold all blocks\r", Duration::from_millis(15));
    assert!(
        s.wait_for_screen("… 3 lines", Duration::from_secs(8)),
        "{}",
        s.output_tail()
    );
    assert!(
        s.wait_for_screen_without("hidden first body", Duration::from_secs(5)),
        "{}",
        s.output_tail()
    );
    capture_pty_frame("code-folds-outline-semantic", 110, 34, &s.buffer);
    assert_eq!(
        std::fs::read_to_string(root.join("00-structure.rs")).unwrap(),
        content
    );
    // Focus the persistent outline and navigate to the second symbol.
    s.send(b"\x0b");
    s.send_slowly(b"Symbol outline\r", Duration::from_millis(15));
    s.send(b"j\r");
    assert!(
        s.wait_for_screen("Ln 6", Duration::from_secs(10)),
        "{}",
        s.output_tail()
    );
    let receipts = std::fs::read_to_string(root.join("structure-lsp.jsonl")).unwrap();
    assert!(receipts.contains("textDocument/semanticTokens/full"));
    // The declaration token uses the server legend and active theme role.
    let ratatui::style::Color::Rgb(red, green, blue) =
        glass_tui::theme::workspace::Palette::for_theme(0, false).function
    else {
        panic!("the fixture theme must provide an RGB function color");
    };
    let semantic_color = format!("{red};{green};{blue}");
    assert!(
        s.buffer
            .windows(semantic_color.len())
            .any(|w| w == semantic_color.as_bytes())
    );
    s.send(b"\x0b");
    s.send_slowly(b"Unfold all blocks\r", Duration::from_millis(15));
    assert!(
        s.wait_for_screen("hidden second body", Duration::from_secs(5)),
        "{}",
        s.output_tail()
    );
}

#[test]
fn debugger_console_evaluates_edits_locals_and_rejects_old_stop_previews_in_real_pty() {
    if std::env::var("GLASS_E2E").ok().as_deref() != Some("1") {
        return;
    }
    let root = workspace_root();
    let _cleanup = TemporaryProjectGuard(root.clone());
    std::fs::write(root.join("00-main.rs"), "fn main() {}\n").unwrap();
    std::fs::write(
        root.join("adapter.py"),
        include_str!("fixtures/fake_dap_console.py"),
    )
    .unwrap();
    std::fs::write(root.join("glass.toml"),"[dap.fixture]\ncommand='python3'\nargs=['adapter.py']\nfollow_source=true\n[dap.fixture.launch]\nprogram='fixture'\n").unwrap();
    let fake = fake_core_binary(&root);
    let mut s = Session::start_with_core_binary(&binary(), &root, 110, 34, Some(&fake));
    s.wait_for_agent_surface();
    send_alt_digit(&mut s, b'2');
    s.send_slowly(b":open 00-main.rs\r", Duration::from_millis(15));
    assert!(s.wait_for_screen("EDITOR", Duration::from_secs(10)));
    s.send(b"\x0b");
    s.send_slowly(b"Run and Debug\r", Duration::from_millis(15));
    assert!(
        s.wait_for_screen("Debug fixture", Duration::from_secs(10)),
        "{}",
        s.output_tail()
    );
    s.send(b"j\r");
    let deadline = Instant::now() + Duration::from_secs(20);
    loop {
        s.settle(Duration::from_millis(200));
        if s.output_tail().contains("Enter/Y approve") {
            s.send(b"y");
        }
        if std::fs::read_to_string(root.join("console-dap.jsonl"))
            .unwrap_or_default()
            .contains("\"command\": \"configurationDone\"")
        {
            break;
        }
        assert!(Instant::now() < deadline, "{}", s.output_tail());
    }
    s.settle(Duration::from_secs(2));
    s.send(b"\x0b");
    s.send_slowly(b"Debug console\r", Duration::from_millis(15));
    assert!(
        s.wait_for_screen("Console ready", Duration::from_secs(10)),
        "{}",
        s.output_tail()
    );
    s.send_slowly(b"count + 1\r", Duration::from_millis(15));
    assert!(
        s.wait_for_screen("= 42", Duration::from_secs(10)),
        "{}",
        s.output_tail()
    );
    assert!(s.wait_for_screen("Console ready", Duration::from_secs(10)));
    s.send(b"\t");
    assert!(
        s.wait_for_screen("count = 41", Duration::from_secs(10)),
        "{}",
        s.output_tail()
    );
    s.send(b"e\x1555\r");
    assert!(
        s.wait_for_screen("REVIEW VARIABLE CHANGE", Duration::from_secs(8)),
        "{}",
        s.output_tail()
    );
    capture_pty_frame("debug-variable-preview", 110, 34, &s.buffer);
    assert!(
        !std::fs::read_to_string(root.join("console-dap.jsonl"))
            .unwrap()
            .contains("\"command\": \"setVariable\"")
    );
    s.send(b"y");
    assert!(
        s.wait_for_screen("count = 55", Duration::from_secs(10)),
        "{}",
        s.output_tail()
    );
    // Inspect children, switch to the caller frame, then return to the original frame.
    s.send(b"j\r");
    assert!(
        s.wait_for_screen("field = 99", Duration::from_secs(8)),
        "{}",
        s.output_tail()
    );
    s.send(b"\x7f]");
    assert!(
        s.wait_for_screen("frame 20", Duration::from_secs(8)),
        "{}",
        s.output_tail()
    );
    assert!(
        s.wait_for_screen("count = 100", Duration::from_secs(8)),
        "{}",
        s.output_tail()
    );
    s.send(b"[");
    assert!(s.wait_for_screen("count = 55", Duration::from_secs(8)));
    s.send(b"e\x1555\r");
    assert!(s.wait_for_screen("REVIEW VARIABLE CHANGE", Duration::from_secs(8)));
    std::fs::write(root.join(".fake-change-stop"), "").unwrap();
    assert!(
        s.wait_for_screen_without("REVIEW VARIABLE CHANGE", Duration::from_secs(10)),
        "{}",
        s.output_tail()
    );
    s.send(b"y");
    s.settle(Duration::from_millis(500));
    let rows = std::fs::read_to_string(root.join("console-dap.jsonl")).unwrap();
    assert_eq!(
        rows.lines()
            .filter(|l| l.contains("\"command\": \"setVariable\""))
            .count(),
        1
    );
    assert!(rows.lines().any(|line| {
        serde_json::from_str::<serde_json::Value>(line).is_ok_and(|r| {
            r["command"] == "evaluate"
                && r["arguments"]["context"] == "repl"
                && r["arguments"]["frameId"] == 10
        })
    }));
    capture_pty_frame("debug-console-locals", 110, 34, &s.buffer);
}

#[test]
fn configured_language_servers_start_and_route_mixed_files_in_real_pty() {
    if std::env::var("GLASS_E2E").ok().as_deref() != Some("1") {
        return;
    }
    let root = workspace_root();
    let _cleanup = TemporaryProjectGuard(root.clone());
    let fixture =
        std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/fake_lsp_routes.py");
    std::fs::write(root.join("a.rs"), "fn a() {}\n").unwrap();
    std::fs::write(root.join("b.py"), "def b(): pass\n").unwrap();
    std::fs::write(root.join("glass.toml"),format!("[lsp.rust]\ncommand='python3'\nargs=['{}','rust']\n[lsp.python]\ncommand='python3'\nargs=['{}','python']\n",fixture.display(),fixture.display())).unwrap();
    let fake = fake_core_binary(&root);
    let mut s = Session::start_with_core_binary(&binary(), &root, 110, 34, Some(&fake));
    s.wait_for_agent_surface();
    send_alt_digit(&mut s, b'2');
    for (path, label) in [("b.py", "python_only"), ("a.rs", "rust_only")] {
        s.send_slowly(
            format!(":open {path}\r").as_bytes(),
            Duration::from_millis(15),
        );
        assert!(
            s.wait_for_screen("EDITOR", Duration::from_secs(10)),
            "{}",
            s.output_tail()
        );
        s.send(b"\x0b");
        s.send_slowly(b"Complete code\r", Duration::from_millis(15));
        assert!(
            s.wait_for_screen(label, Duration::from_secs(15)),
            "{}",
            s.output_tail()
        );
        capture_pty_frame(&format!("language-routing-{path}"), 110, 34, &s.buffer);
        s.send(b"\x1b");
        assert!(s.wait_for_screen("EDITOR", Duration::from_secs(10)));
        s.send(b"\x0b");
        s.send_slowly(b"Diagnostics\r", Duration::from_millis(15));
        assert!(
            s.wait_for_screen("Diagnostics refreshed", Duration::from_secs(15)),
            "{}",
            s.output_tail()
        );
        assert!(!s.output_tail().contains("requires SERVER PATH"));
        assert!(
            s.wait_for_screen(
                &format!("{}_diagnostic", label.trim_end_matches("_only")),
                Duration::from_secs(15),
            ),
            "{}",
            s.output_tail()
        );
        capture_pty_frame(
            &format!("contextual-diagnostics-{path}"),
            110,
            34,
            &s.buffer,
        );
        s.send(b"\x1b");
        assert!(s.wait_for_screen("EDITOR", Duration::from_secs(10)));
        s.send(b"\x1b");
        assert!(s.wait_for_screen("FILES", Duration::from_secs(10)));
    }
    capture_pty_frame("language-routing-mixed", 110, 34, &s.buffer);
    for (language, other) in [("rust", "b.py"), ("python", "a.rs")] {
        let log = std::fs::read_to_string(root.join(format!("route-{language}.jsonl"))).unwrap();
        assert!(
            !log.lines()
                .filter(|line| line.contains("textDocument/didOpen"))
                .any(|line| line.contains(other))
        );
        assert_eq!(
            log.lines()
                .filter(|line| line.contains("\"method\": \"initialize\""))
                .count(),
            1
        );
    }
}

#[test]
fn imported_coverage_opens_uncovered_source_and_hides_stale_annotations_in_real_pty() {
    if std::env::var("GLASS_E2E").ok().as_deref() != Some("1") {
        return;
    }
    let root = workspace_root();
    let _cleanup = TemporaryProjectGuard(root.clone());
    std::fs::write(root.join("a.rs"), "fn one() {}\nfn two() {}\n").unwrap();
    std::fs::write(
        root.join("lcov.info"),
        "SF:a.rs\nDA:1,1\nDA:2,0\nend_of_record\n",
    )
    .unwrap();
    let fake = fake_core_binary(&root);
    let mut s = Session::start_with_core_binary(&binary(), &root, 110, 34, Some(&fake));
    s.wait_for_agent_surface();
    send_alt_digit(&mut s, b'2');
    s.send(b"\x0b");
    s.send_slowly(b"Test coverage\r", Duration::from_millis(15));
    assert!(
        s.wait_for_screen("Import LCOV", Duration::from_secs(10)),
        "{}",
        s.output_tail()
    );
    s.send(b"\x15");
    s.send_slowly(b"lcov.info\r", Duration::from_millis(15));
    assert!(
        s.wait_for_screen("50.0%", Duration::from_secs(10)),
        "{}",
        s.output_tail()
    );
    capture_pty_frame("coverage-file-totals", 110, 34, &s.buffer);
    s.send(b"\r");
    assert!(
        s.wait_for_screen("Ln 2", Duration::from_secs(10)),
        "{}",
        s.output_tail()
    );
    assert!(
        s.wait_for_screen("uncovered", Duration::from_secs(5)),
        "{}",
        s.output_tail()
    );
    capture_pty_frame("coverage-source-lines", 110, 34, &s.buffer);
    s.send(b"i");
    s.send(b"\x1b[200~// edit\x1b[201~");
    assert!(
        s.wait_for_screen_without("uncovered", Duration::from_secs(8)),
        "{}",
        s.output_tail()
    );
}

#[test]
#[cfg(target_os = "linux")]
fn debugger_process_attach_restart_and_run_to_cursor_work_in_real_pty() {
    if std::env::var("GLASS_E2E").ok().as_deref() != Some("1") {
        return;
    }
    struct Target(std::process::Child);
    impl Drop for Target {
        fn drop(&mut self) {
            let _ = self.0.kill();
            let _ = self.0.wait();
        }
    }
    let target = Target(
        Command::new("python3")
            .args(["-c", "import time; time.sleep(120)"])
            .spawn()
            .unwrap(),
    );
    let root = workspace_root();
    let _cleanup = TemporaryProjectGuard(root.clone());
    std::fs::write(root.join("00-main.rs"), "fn one() {}\nfn two() {}\n").unwrap();
    std::fs::write(
        root.join("adapter.py"),
        include_str!("fixtures/fake_dap_workflows.py"),
    )
    .unwrap();
    std::fs::write(root.join("glass.toml"),"[dap.fixture]\ncommand='python3'\nargs=['adapter.py']\nfollow_source=true\n[dap.fixture.attach]\nname='fixture'\n").unwrap();
    let fake = fake_core_binary(&root);
    let mut s = Session::start_with_core_binary(&binary(), &root, 110, 34, Some(&fake));
    s.wait_for_agent_surface();
    send_alt_digit(&mut s, b'2');
    s.send_slowly(b":open 00-main.rs\r", Duration::from_millis(15));
    assert!(s.wait_for_screen("EDITOR", Duration::from_secs(10)));
    s.send(b"\x0b");
    s.send_slowly(b"Attach debugger to process\r", Duration::from_millis(15));
    assert!(
        s.wait_for_screen("DAP profile: fixture", Duration::from_secs(10)),
        "{}",
        s.output_tail()
    );
    s.send_slowly(
        format!("/{}\r", target.0.id()).as_bytes(),
        Duration::from_millis(15),
    );
    s.send(b"\r");
    assert!(
        s.wait_for_screen("Review this debugger action", Duration::from_secs(10)),
        "{}",
        s.output_tail()
    );
    s.send(b"y");
    assert!(
        s.wait_for_screen("Paused · Space d Debug actions", Duration::from_secs(15)),
        "{}",
        s.output_tail()
    );
    s.send(b"j");
    assert!(
        s.wait_for_screen("Ln 2", Duration::from_secs(5)),
        "{}",
        s.output_tail()
    );
    s.send(b"\x0b");
    s.send_slowly(b"Run to cursor\r", Duration::from_millis(15));
    assert!(
        s.wait_for_screen("Run to 00-main.rs:2", Duration::from_secs(10)),
        "{}",
        s.output_tail()
    );
    capture_pty_frame("debug-run-to-cursor-review", 110, 34, &s.buffer);
    s.send(b"y");
    assert!(
        s.wait_for_screen("Debug · 00-main.rs:2", Duration::from_secs(10)),
        "{}",
        s.output_tail()
    );
    s.send(b"\x0b");
    s.send_slowly(b"Restart debug session\r", Duration::from_millis(15));
    assert!(
        s.wait_for_screen("Restart debug session fixture", Duration::from_secs(10)),
        "{}",
        s.output_tail()
    );
    s.send(b"y");
    assert!(
        s.wait_for_screen("Debug · 00-main.rs:1", Duration::from_secs(10)),
        "{}",
        s.output_tail()
    );
    let log = std::fs::read_to_string(root.join("workflow-dap.jsonl")).unwrap();
    let requests: Vec<serde_json::Value> = log
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect();
    assert!(
        requests
            .iter()
            .any(|r| r["command"] == "attach" && r["arguments"]["processId"] == target.0.id())
    );
    assert!(requests.iter().any(|r| r["command"] == "restart"));
    let points: Vec<_> = requests
        .iter()
        .filter(|r| r["command"] == "setBreakpoints")
        .map(|r| &r["arguments"]["breakpoints"])
        .collect();
    assert!(
        points
            .windows(2)
            .any(|pair| pair[0][0]["line"] == 2 && pair[1].as_array().is_some_and(Vec::is_empty))
    );
}

#[test]
fn whole_file_binary_conflicts_can_be_reviewed_and_renamed_in_real_pty() {
    if std::env::var("GLASS_E2E").ok().as_deref() != Some("1") {
        return;
    }
    let root = git_workspace_root();
    let _cleanup = TemporaryProjectGuard(root.clone());
    let git = |args: &[&str]| {
        let result = Command::new("git")
            .current_dir(&root)
            .args(args)
            .output()
            .unwrap();
        assert!(
            result.status.success(),
            "{}",
            String::from_utf8_lossy(&result.stderr)
        );
        String::from_utf8_lossy(&result.stdout).trim().to_owned()
    };
    std::fs::write(root.join("a.bin"), b"base\0").unwrap();
    git(&["add", "a.bin"]);
    git(&["commit", "-qm", "base"]);
    let branch = git(&["branch", "--show-current"]);
    git(&["branch", "other"]);
    std::fs::write(root.join("a.bin"), b"ours\0\xff").unwrap();
    git(&["commit", "-qam", "ours"]);
    git(&["checkout", "-q", "other"]);
    std::fs::write(root.join("a.bin"), b"theirs\0\xfe").unwrap();
    git(&["commit", "-qam", "theirs"]);
    assert!(
        !Command::new("git")
            .current_dir(&root)
            .args(["merge", "--no-edit", &branch])
            .status()
            .unwrap()
            .success()
    );
    let fake = fake_core_binary(&root);
    let mut s = Session::start_with_core_binary(&binary(), &root, 110, 34, Some(&fake));
    s.wait_for_agent_surface();
    send_alt_digit(&mut s, b'5');
    s.send(b"u");
    assert!(
        s.wait_for_screen("1/1 a.bin", Duration::from_secs(10)),
        "{}",
        s.output_tail()
    );
    s.send(b"f");
    assert!(
        s.wait_for_screen("WHOLE-FILE CONFLICT", Duration::from_secs(10)),
        "{}",
        s.output_tail()
    );
    s.send(b"3\t\x15");
    s.send_slowly(b"resolved.bin\t\r", Duration::from_millis(15));
    assert!(
        s.wait_for_screen("Replace and stage the whole file", Duration::from_secs(10)),
        "{}",
        s.output_tail()
    );
    capture_pty_frame("whole-binary-conflict-review", 110, 34, &s.buffer);
    assert!(!root.join("resolved.bin").exists());
    s.send(b"y");
    assert!(
        s.wait_for_screen("0 unresolved", Duration::from_secs(10)),
        "{}",
        s.output_tail()
    );
    assert_eq!(
        std::fs::read(root.join("resolved.bin")).unwrap(),
        b"ours\0\xff"
    );
    assert!(!root.join("a.bin").exists());
    assert!(git(&["diff", "--name-only", "--diff-filter=U"]).is_empty());
}

#[test]
fn selected_stash_hunks_preserve_other_edits_and_review_drop_in_real_pty() {
    if std::env::var("GLASS_E2E").ok().as_deref() != Some("1") {
        return;
    }
    let root = git_workspace_root();
    let _cleanup = TemporaryProjectGuard(root.clone());
    let git = |args: &[&str]| {
        let r = Command::new("git")
            .current_dir(&root)
            .args(args)
            .output()
            .unwrap();
        assert!(r.status.success(), "{}", String::from_utf8_lossy(&r.stderr));
        String::from_utf8_lossy(&r.stdout).trim().to_owned()
    };
    let original = (0..60).map(|i| format!("line {i}\n")).collect::<String>();
    std::fs::write(root.join("a.txt"), &original).unwrap();
    std::fs::write(root.join("b.txt"), "old").unwrap();
    git(&["add", "."]);
    git(&["commit", "-qm", "base"]);
    std::fs::write(
        root.join("a.txt"),
        original
            .replace("line 1\n", "first changed\n")
            .replace("line 55\n", "last changed\n"),
    )
    .unwrap();
    std::fs::write(root.join("b.txt"), "staged").unwrap();
    git(&["add", "b.txt"]);
    let staged = git(&["diff", "--cached"]);
    let fake = fake_core_binary(&root);
    let mut s = Session::start_with_core_binary(&binary(), &root, 110, 34, Some(&fake));
    s.wait_for_agent_surface();
    send_alt_digit(&mut s, b'5');
    s.send(b"\x0b");
    s.send_slowly(b"Selective stash\r", Duration::from_millis(15));
    assert!(
        s.wait_for_screen("a.txt", Duration::from_secs(10)),
        "{}",
        s.output_tail()
    );
    s.send(b"h");
    assert!(
        s.wait_for_screen("SELECTIVE STASH · HUNKS", Duration::from_secs(10)),
        "{}",
        s.output_tail()
    );
    s.send(b" \r");
    assert!(
        s.wait_for_screen("Stash selected hunks", Duration::from_secs(10)),
        "{}",
        s.output_tail()
    );
    capture_pty_frame("selective-stash-hunk-review", 110, 34, &s.buffer);
    s.send(b"y");
    assert!(
        s.wait_for_screen("Selected changes stashed as", Duration::from_secs(10)),
        "{}",
        s.output_tail()
    );
    assert_eq!(git(&["diff", "--cached"]), staged);
    let remaining = std::fs::read_to_string(root.join("a.txt")).unwrap();
    assert!(remaining.contains("last changed"));
    assert!(!remaining.contains("first changed"));
    s.settle(Duration::from_millis(500));
    s.send(b"\t");
    assert!(
        s.wait_for_screen("[Stashes]", Duration::from_secs(8)),
        "{}",
        s.output_tail()
    );
    s.send(b"d");
    assert!(
        s.wait_for_screen("Drop stash", Duration::from_secs(8)),
        "{}",
        s.output_tail()
    );
    s.send(b"y");
    assert!(
        s.wait_for_screen(
            "Stash dropped; recovery ref retained",
            Duration::from_secs(10)
        ),
        "{}",
        s.output_tail()
    );
    assert!(git(&["stash", "list"]).is_empty());
    assert!(!git(&["for-each-ref", "refs/glass/dropped-stashes/"]).is_empty());
}

#[test]
fn repository_signing_and_signed_tag_verification_work_in_real_pty() {
    if std::env::var("GLASS_E2E").ok().as_deref() != Some("1") {
        return;
    }
    if Command::new("ssh-keygen").arg("-V").output().is_err() {
        return;
    }
    let root = git_workspace_root();
    let _cleanup = TemporaryProjectGuard(root.clone());
    let key = root.join(".test-signing-key");
    assert!(
        Command::new("ssh-keygen")
            .args(["-q", "-t", "ed25519", "-N", "", "-f"])
            .arg(&key)
            .status()
            .unwrap()
            .success()
    );
    let allowed = root.join(".test-allowed");
    std::fs::write(
        &allowed,
        format!(
            "glass@example.test {}",
            std::fs::read_to_string(key.with_extension("pub")).unwrap()
        ),
    )
    .unwrap();
    let fake = fake_core_binary(&root);
    let mut s = Session::start_with_core_binary(&binary(), &root, 110, 34, Some(&fake));
    s.wait_for_agent_surface();
    send_alt_digit(&mut s, b'5');
    s.send(b"\x0b");
    s.send_slowly(b"Configure repository signing\r", Duration::from_millis(15));
    assert!(
        s.wait_for_screen("openpgp▌", Duration::from_secs(10)),
        "{}",
        s.output_tail()
    );
    s.send(b"\x15");
    s.send_slowly(
        format!(
            "ssh\t{}\t{}\t\x15true\t\x15true\r",
            key.display(),
            allowed.display()
        )
        .as_bytes(),
        Duration::from_millis(15),
    );
    assert!(
        s.wait_for_screen(
            "Update repository signing settings",
            Duration::from_secs(10)
        ),
        "{}",
        s.output_tail()
    );
    capture_pty_frame("repository-signing-review", 110, 34, &s.buffer);
    s.send(b"y");
    assert!(
        s.wait_for_screen("Signing settings saved", Duration::from_secs(10)),
        "{}",
        s.output_tail()
    );
    s.send(b"\x0b");
    s.send_slowly(b"Create release tag\r", Duration::from_millis(15));
    assert!(
        s.wait_for_screen("true", Duration::from_secs(10)),
        "{}",
        s.output_tail()
    );
    s.send_slowly(
        b"v-native\t\tSigned native release\r",
        Duration::from_millis(15),
    );
    assert!(
        s.wait_for_screen("Create signed tag v-native", Duration::from_secs(10)),
        "{}",
        s.output_tail()
    );
    s.send(b"y");
    assert!(
        s.wait_for_screen("Created signed tag v-native", Duration::from_secs(10)),
        "{}",
        s.output_tail()
    );
    s.send(b"\x0b");
    s.send_slowly(b"Verify commit or tag\r", Duration::from_millis(15));
    assert!(s.wait_for_screen("Commit or annotated tag", Duration::from_secs(10)));
    s.send(b"\x15");
    s.send_slowly(b"refs/tags/v-native\r", Duration::from_millis(15));
    assert!(
        s.wait_for_screen("Verified signature", Duration::from_secs(10)),
        "{}",
        s.output_tail()
    );
    capture_pty_frame("signed-tag-verification", 110, 34, &s.buffer);
}

#[test]
fn phone_workflows_keep_drafts_selections_editor_state_and_fields_visible() {
    if std::env::var("GLASS_E2E").ok().as_deref() != Some("1") {
        return;
    }
    let root = git_workspace_root();
    let _cleanup = TemporaryProjectGuard(root.clone());
    let mut report = String::new();
    for i in 0..14 {
        let path = format!("src/billing/reporting/customer_invoice_reconciliation_batch_{i:02}.py");
        let full = root.join(&path);
        std::fs::create_dir_all(full.parent().unwrap()).unwrap();
        std::fs::write(full, format!("def batch_{i:02}():\n    return 0\n")).unwrap();
        report.push_str(&format!("SF:{path}\nDA:1,0\nDA:2,0\nend_of_record\n"));
    }
    std::fs::write(root.join("lcov.info"), report).unwrap();
    let fake = fake_core_binary(&root);
    let mut s = Session::start_with_core_binary(&binary(), &root, 42, 20, Some(&fake));
    s.wait_for_agent_surface();
    let draft = format!(
        "{} café 日本語\nFINAL_DRAFT",
        "preserve this draft ".repeat(20)
    );
    s.send(format!("\x1b[200~{draft}\x1b[201~").as_bytes());
    assert!(
        s.wait_for_screen("FINAL_DRAFT▌", Duration::from_secs(10)),
        "{}",
        s.output_tail()
    );
    assert!(
        s.wait_for_screen("Enter sends", Duration::from_secs(5)),
        "{}",
        s.output_tail()
    );
    capture_pty_frame("phone-fixed-multiline-draft", 42, 20, &s.buffer);
    fn resize(s: &mut Session, columns: u16, rows: u16) {
        let window = libc::winsize {
            ws_row: rows,
            ws_col: columns,
            ws_xpixel: 0,
            ws_ypixel: 0,
        };
        s.terminal.set_size(rows, columns);
        // SAFETY: the descriptor belongs to this test's PTY and the size lives
        // through the ioctl. Signal only the exact Glass process we spawned.
        unsafe {
            assert_eq!(
                libc::ioctl(s.master.as_raw_fd(), libc::TIOCSWINSZ, &window),
                0
            );
            libc::kill(s.child.id() as libc::pid_t, libc::SIGWINCH);
        }
        s.settle(Duration::from_millis(400));
    }
    resize(&mut s, 42, 12);
    assert!(
        s.wait_for_screen("FINAL_DRAFT▌", Duration::from_secs(5)),
        "{}",
        s.output_tail()
    );
    assert!(
        s.wait_for_screen("Enter sends", Duration::from_secs(5)),
        "{}",
        s.output_tail()
    );
    capture_pty_frame("phone-keyboard-fixed-draft", 42, 12, &s.buffer);
    resize(&mut s, 42, 20);
    send_alt_digit(&mut s, b'2');
    s.send(b"\x0b");
    s.send_slowly(b"Test coverage\r", Duration::from_millis(15));
    assert!(
        s.wait_for_screen("Import LCOV", Duration::from_secs(10)),
        "{}",
        s.output_tail()
    );
    s.send(b"\x15");
    s.send_slowly(b"lcov.info\r", Duration::from_millis(15));
    assert!(
        s.wait_for_screen("Coverage imported", Duration::from_secs(10)),
        "{}",
        s.output_tail()
    );
    s.send(b"jjjjjjj");
    assert!(
        s.wait_for_screen("batch_07.py", Duration::from_secs(10)),
        "{}",
        s.output_tail()
    );
    assert!(s.output_tail().contains('›'));
    capture_pty_frame("phone-fixed-coverage-selection", 42, 20, &s.buffer);
    s.send(b"\r");
    assert!(
        s.wait_for_screen("EDITOR", Duration::from_secs(10)),
        "{}",
        s.output_tail()
    );
    assert!(
        s.output_tail()
            .lines()
            .next()
            .unwrap()
            .contains("batch_07.py")
    );
    s.send(b"i\x1b[200~# changed \x1b[201~");
    assert!(
        s.wait_for_screen("UNSAVED", Duration::from_secs(10)),
        "{}",
        s.output_tail()
    );
    assert!(s.output_tail().lines().next().unwrap().contains("INSERT"));
    capture_pty_frame("phone-fixed-editor-state", 42, 20, &s.buffer);
    s.send(b"\x1b");
    s.settle(Duration::from_millis(200));
    s.send(b"\x1b");
    assert!(
        s.wait_for_screen("discard and leave editor", Duration::from_secs(8)),
        "{}",
        s.output_tail()
    );
    s.send(b"D");
    // Discard offers an explicit retry while a snapshot holds the workspace.
    // Exercise that action instead of depending on a free lock at one instant.
    let discard_deadline = std::time::Instant::now() + Duration::from_secs(10);
    while !s.wait_for_screen("FILES", Duration::from_millis(400)) {
        assert!(
            std::time::Instant::now() < discard_deadline,
            "{}",
            s.output_tail()
        );
        assert!(
            s.output_tail().contains("Discard failed"),
            "{}",
            s.output_tail()
        );
        s.send(b"D");
    }
    send_alt_digit(&mut s, b'5');
    assert!(
        s.wait_for_screen("CHANGES", Duration::from_secs(10)),
        "{}",
        s.output_tail()
    );
    s.send(b"\r");
    assert!(
        s.wait_for_screen("Esc back", Duration::from_secs(10)),
        "{}",
        s.output_tail()
    );
    assert!(!s.output_tail().contains("CHANGES"));
    s.send(b"\x1b");
    assert!(
        s.wait_for_screen("CHANGES", Duration::from_secs(10)),
        "{}",
        s.output_tail()
    );
    s.settle(Duration::from_millis(1200));
    assert!(s.output_tail().contains("CHANGES"), "{}", s.output_tail());
    capture_pty_frame("phone-fixed-diff-return-to-files", 42, 20, &s.buffer);
    s.send(b"\x0b");
    s.send_slowly(b"Selective stash\r", Duration::from_millis(15));
    assert!(
        s.wait_for_screen("a-first.txt", Duration::from_secs(10)),
        "{}",
        s.output_tail()
    );
    s.send(b"jjjjjjjj");
    assert!(
        s.wait_for_screen("batch_05.py", Duration::from_secs(10)),
        "{}",
        s.output_tail()
    );
    assert!(
        s.output_tail()
            .split_once('›')
            .unwrap()
            .1
            .contains("batch_05.py")
    );
    s.send(b" ");
    assert!(s.wait_for_screen("› [x]", Duration::from_secs(5)));
    capture_pty_frame("phone-fixed-stash-ninth-selection", 42, 20, &s.buffer);
    s.send(b"\x1b");
    s.settle(Duration::from_millis(300));
    resize(&mut s, 42, 12);
    s.send(b"\x0b");
    s.send_slowly(b"Configure repository signing\r", Duration::from_millis(15));
    assert!(
        s.wait_for_screen("openpgp▌", Duration::from_secs(10)),
        "{}",
        s.output_tail()
    );
    s.send(b"\t\t\t\t");
    assert!(
        s.wait_for_screen("Field 5/5", Duration::from_secs(10)),
        "{}",
        s.output_tail()
    );
    assert!(s.output_tail().contains("Sign tags"));
    assert!(s.output_tail().contains("false▌"));
    capture_pty_frame("phone-keyboard-fixed-signing", 42, 12, &s.buffer);
}

#[test]
fn workspace_themes_change_existing_editor_and_support_no_color_in_real_pty() {
    if std::env::var("GLASS_E2E").ok().as_deref() != Some("1") {
        return;
    }
    use std::os::unix::fs::PermissionsExt;
    let root = workspace_root();
    let _cleanup = TemporaryProjectGuard(root.clone());
    std::fs::write(
        root.join("invoice_service.py"),
        "def subtotal(items):\n    return sum(items)\n",
    )
    .unwrap();
    let fake = fake_core_binary(&root);
    let launcher = root.join("theme-glass");
    let real = serde_json::to_string(&binary()).unwrap();
    let launch = |no_color: bool| {
        std::fs::write(&launcher,format!("#!/usr/bin/env python3\nimport os,sys\nenv=dict(os.environ)\nenv.pop('GLASS_TUI_THEME',None)\nenv.pop('NO_COLOR',None)\n{}\nenv['TERM']='xterm-256color'\nenv['COLORTERM']='truecolor'\nos.execve({real},[{real}]+sys.argv[1:],env)\n",if no_color {"env['NO_COLOR']='1'"}else{""})).unwrap();
        std::fs::set_permissions(&launcher, std::fs::Permissions::from_mode(0o700)).unwrap();
        let mut s =
            Session::start_with_core_binary(launcher.to_str().unwrap(), &root, 80, 24, Some(&fake));
        s.wait_for_agent_surface();
        send_alt_digit(&mut s, b'2');
        s.send_slowly(b":open invoice_service.py\r", Duration::from_millis(15));
        assert!(
            s.wait_for_screen("EDITOR", Duration::from_secs(10)),
            "{}",
            s.output_tail()
        );
        s
    };
    let mut s = launch(false);
    for name in ["Light", "Ocean", "Monochrome", "Terminal", "Aurora"] {
        s.send(b"\x0b");
        s.send_slowly(
            format!("workspace theme {name}\r").as_bytes(),
            Duration::from_millis(15),
        );
        assert!(
            s.wait_for_screen(&format!("Theme preview {name}"), Duration::from_secs(10)),
            "{}",
            s.output_tail()
        );
        assert!(s.output_tail().contains("Enter keep"));
        assert!(s.output_tail().contains("Esc cancel"));
        assert!(s.output_tail().contains("fn main"));
        s.send(b"\x1b[13u");
        assert!(
            s.wait_for_screen(&format!("Workspace theme {name}"), Duration::from_secs(10)),
            "{}",
            s.output_tail()
        );
        assert!(s.output_tail().contains("subtotal"));
        let expected = match name {
            "Light" => vt100::Color::Rgb(247, 248, 250),
            "Terminal" => vt100::Color::Default,
            _ => vt100::Color::Rgb(17, 22, 30),
        };
        assert_eq!(s.terminal.screen().cell(0, 0).unwrap().bgcolor(), expected);
        capture_pty_frame(&format!("theme-{}", name.to_lowercase()), 80, 24, &s.buffer);
    }
    drop(s);
    let mut s = launch(true);
    s.send(b"\x0b");
    s.send_slowly(b"workspace theme Light\r", Duration::from_millis(15));
    assert!(
        s.wait_for_screen("Theme preview Light", Duration::from_secs(10)),
        "{}",
        s.output_tail()
    );
    s.send(b"\x1b[13u");
    assert!(
        s.wait_for_screen("Workspace theme Light", Duration::from_secs(10)),
        "{}",
        s.output_tail()
    );
    for row in 0..24 {
        for col in 0..80 {
            let cell = s.terminal.screen().cell(row, col).unwrap();
            assert_eq!(cell.fgcolor(), vt100::Color::Default);
            assert_eq!(cell.bgcolor(), vt100::Color::Default);
        }
    }
    capture_pty_frame("theme-no-color", 80, 24, &s.buffer);
}

#[test]
fn open_documents_keep_dirty_text_and_phone_overflow_in_real_pty() {
    if std::env::var("GLASS_E2E").ok().as_deref() != Some("1") {
        return;
    }
    let root = workspace_root();
    let _cleanup = TemporaryProjectGuard(root.clone());
    std::fs::create_dir_all(root.join("src/billing")).unwrap();
    std::fs::write(root.join("src/billing/invoice_A.rs"), "fn invoice_A() {}\n").unwrap();
    std::fs::write(root.join("src/billing/invoice_B.rs"), "fn invoice_B() {}\n").unwrap();
    let fake = fake_core_binary(&root);
    let mut s = Session::start_with_core_binary(&binary(), &root, 80, 24, Some(&fake));
    s.wait_for_agent_surface();
    send_alt_digit(&mut s, b'2');
    s.send_slowly(
        b":open src/billing/invoice_A.rs\r",
        Duration::from_millis(15),
    );
    assert!(
        s.wait_for_screen("EDITOR", Duration::from_secs(10)),
        "{}",
        s.output_tail()
    );
    s.send(b"i\x1b[200~// DIRTY_INVOICE \x1b[201~");
    assert!(
        s.wait_for_screen("UNSAVED", Duration::from_secs(10)),
        "{}",
        s.output_tail()
    );
    s.send(b"\x1b");
    s.send(b"\x0b");
    s.send_slowly(
        b"open src/billing/invoice_B.rs\r",
        Duration::from_millis(15),
    );
    assert!(
        s.wait_for_screen("fn invoice_B", Duration::from_secs(10)),
        "{}",
        s.output_tail()
    );
    assert!(
        s.output_tail().contains("invoice_A.rs"),
        "open tabs must include the other file: {}",
        s.output_tail()
    );
    s.send(b"\x0b");
    s.send_slowly(b"Open files\r", Duration::from_millis(15));
    assert!(
        s.wait_for_screen("OPEN FILES", Duration::from_secs(10)),
        "{}",
        s.output_tail()
    );
    s.send_slowly(b"invoice_A.rs\r", Duration::from_millis(15));
    assert!(
        s.wait_for_screen("DIRTY_INVOICE", Duration::from_secs(10)),
        "{}",
        s.output_tail()
    );
    assert!(s.output_tail().contains("UNSAVED"));
    s.set_window(42, 20);
    unsafe {
        libc::kill(s.child.id() as libc::pid_t, libc::SIGWINCH);
    }
    assert!(
        s.wait_for_screen("other files", Duration::from_secs(10)),
        "{}",
        s.output_tail()
    );
    capture_pty_frame("open-documents-phone", 42, 20, &s.buffer);
    s.send(b"\x1b[<0;10;2M\x1b[<0;10;2m");
    assert!(
        s.wait_for_screen("OPEN FILES", Duration::from_secs(10)),
        "{}",
        s.output_tail()
    );
    s.send(b"\x1b");
    assert!(
        s.wait_for_screen("EDITOR", Duration::from_secs(10)),
        "{}",
        s.output_tail()
    );
    s.set_window(42, 12);
    unsafe {
        libc::kill(s.child.id() as libc::pid_t, libc::SIGWINCH);
    }
    assert!(
        s.wait_for_screen("UNSAVED", Duration::from_secs(10)),
        "{}",
        s.output_tail()
    );
    assert!(
        s.wait_for_screen("NORMAL", Duration::from_secs(10)),
        "{}",
        s.output_tail()
    );
    capture_pty_frame("open-documents-phone-keyboard", 42, 12, &s.buffer);
    assert_eq!(
        std::fs::read_to_string(root.join("src/billing/invoice_A.rs")).unwrap(),
        "fn invoice_A() {}\n"
    );
}
