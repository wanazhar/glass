//! Clipboard access for the managed X11 session, through `xclip` on the
//! session's private display.

use std::io::{Read, Write};
use std::path::Path;
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use serde_json::{Value, json};

use super::{Desktop, Lease};

pub(super) const MAX_CLIPBOARD_BYTES: usize = 4096;
pub(super) const MAX_OWNER_PASTE_BYTES: usize = 64 * 1024;
const XCLIP: &str = "xclip";
const XCLIP_MISSING: &str = "xclip is not installed; install it (for example `sudo apt install xclip`) to use desktop_clipboard";

enum Request<'a> {
    Read,
    Write(&'a str),
}

fn parse(value: &Value) -> Result<(&str, Request<'_>), String> {
    let object = value
        .as_object()
        .ok_or("desktop_clipboard arguments must be an object")?;
    if object
        .keys()
        .any(|key| !matches!(key.as_str(), "action" | "sessionId" | "text"))
    {
        return Err("desktop_clipboard accepts only action, sessionId, and text".into());
    }
    let session_id = value["sessionId"]
        .as_str()
        .ok_or("sessionId is required from desktop_status")?;
    let request = match value["action"].as_str() {
        Some("read") => Request::Read,
        Some("write") => {
            let text = value["text"]
                .as_str()
                .ok_or("text is required when action is write")?;
            if text.len() > MAX_CLIPBOARD_BYTES {
                return Err(format!(
                    "text is limited to {MAX_CLIPBOARD_BYTES} UTF-8 bytes; write it in smaller parts"
                ));
            }
            if text
                .chars()
                .any(|c| c.is_control() && !matches!(c, '\n' | '\t'))
            {
                return Err(
                    "text may contain newline and tab but no other control characters".into(),
                );
            }
            Request::Write(text)
        }
        _ => return Err("action must be `read` or `write`".into()),
    };
    Ok((session_id, request))
}

fn parse_owner_paste(value: &Value) -> Result<(&str, &str), String> {
    let object = value
        .as_object()
        .ok_or("owner paste arguments must be an object")?;
    if object
        .keys()
        .any(|key| !matches!(key.as_str(), "sessionId" | "text"))
    {
        return Err("owner paste accepts only sessionId and text".into());
    }
    let session_id = value["sessionId"]
        .as_str()
        .ok_or("sessionId is required from desktop_status")?;
    let text = value["text"]
        .as_str()
        .filter(|text| !text.is_empty())
        .ok_or("paste needs non-empty text")?;
    if text.len() > MAX_OWNER_PASTE_BYTES {
        return Err(format!(
            "paste is limited to {MAX_OWNER_PASTE_BYTES} UTF-8 bytes"
        ));
    }
    if text
        .chars()
        .any(|c| c.is_control() && !matches!(c, '\n' | '\t'))
    {
        return Err("text may contain newline and tab but no other control characters".into());
    }
    Ok((session_id, text))
}

fn truncate(text: &str) -> &str {
    if text.len() <= MAX_CLIPBOARD_BYTES {
        return text;
    }
    let mut end = MAX_CLIPBOARD_BYTES;
    while !text.is_char_boundary(end) {
        end -= 1;
    }
    &text[..end]
}

fn xclip(display: &str, xauthority: &Path, args: &[&str]) -> Command {
    let mut command = Command::new(XCLIP);
    command
        .args(["-selection", "clipboard"])
        .args(args)
        .env("DISPLAY", display)
        .env("XAUTHORITY", xauthority)
        .env_remove("WAYLAND_DISPLAY");
    command
}

fn spawn_error(error: std::io::Error) -> String {
    if error.kind() == std::io::ErrorKind::NotFound {
        XCLIP_MISSING.to_owned()
    } else {
        format!("Could not run xclip: {error}")
    }
}

pub(super) fn wait_bounded(
    child: &mut std::process::Child,
) -> Result<std::process::ExitStatus, String> {
    let deadline = Instant::now() + Duration::from_secs(2);
    loop {
        if let Some(status) = child.try_wait().map_err(|e| e.to_string())? {
            return Ok(status);
        }
        if Instant::now() >= deadline {
            let _ = child.kill();
            let _ = child.wait();
            return Err("The desktop clipboard did not respond within 2s".into());
        }
        std::thread::sleep(Duration::from_millis(10));
    }
}

fn read(display: &str, xauthority: &Path) -> Result<String, String> {
    let mut child = xclip(display, xauthority, &["-out"])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(spawn_error)?;
    let mut stdout = child.stdout.take().ok_or("xclip produced no output")?;
    let reader = std::thread::spawn(move || read_selection(&mut stdout));
    let status = wait_bounded(&mut child)?;
    let bytes = reader
        .join()
        .map_err(|_| "Clipboard reader stopped")?
        .map_err(|error| error.to_string())?;
    if !status.success() {
        // xclip exits non-zero when nothing owns the clipboard.
        return Ok(String::new());
    }
    Ok(String::from_utf8_lossy(&bytes).into_owned())
}

fn read_selection(reader: &mut impl Read) -> std::io::Result<Vec<u8>> {
    let mut bytes = Vec::new();
    reader
        .take((MAX_CLIPBOARD_BYTES * 4) as u64)
        .read_to_end(&mut bytes)?;
    std::io::copy(reader, &mut std::io::sink())?;
    Ok(bytes)
}

fn write(display: &str, xauthority: &Path, text: &str) -> Result<(), String> {
    // xclip forks a background owner that serves the selection until another
    // client takes it, so the foreground process exits once stdin closes.
    let mut child = xclip(display, xauthority, &["-in"])
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .map_err(spawn_error)?;
    let mut stdin = child.stdin.take().ok_or("xclip accepted no input")?;
    stdin
        .write_all(text.as_bytes())
        .map_err(|e| format!("Could not write the desktop clipboard: {e}"))?;
    drop(stdin);
    if wait_bounded(&mut child)?.success() {
        Ok(())
    } else {
        Err("xclip could not take ownership of the desktop clipboard".into())
    }
}

impl Desktop {
    /// Write the realtime owner's paste text. This private host operation is
    /// deliberately separate from the model-facing clipboard tool: it permits
    /// realistic phone clipboard payloads while keeping the model clipboard
    /// interface at its smaller bounded size.
    pub(super) fn owner_clipboard_write(&self, value: &Value) -> Result<Value, String> {
        let (session_id, text) = parse_owner_paste(value)?;
        // Clipboard contents can be credentials. Keep lifecycle control for
        // the bounded xclip write so the validated desktop cannot be replaced
        // underneath the write; the session lock itself is still released
        // before spawning xclip.
        let _control = self
            .control
            .lock()
            .map_err(|_| "Desktop control unavailable")?;
        let guard = self
            .session
            .lock()
            .map_err(|_| "Desktop state unavailable")?;
        let (display, xauthority) = {
            let session = guard
                .as_ref()
                .ok_or("No managed desktop session is running")?;
            if session.id != session_id {
                return Err(
                    "The managed desktop session changed; call desktop_status and observe again"
                        .into(),
                );
            }
            if session.lease == Lease::ReadOnly {
                return Err("Desktop input lease is read-only".into());
            }
            (
                session.display.clone(),
                session.directory.join("Xauthority"),
            )
        };
        drop(guard);
        write(&display, &xauthority, text)?;
        Ok(json!({"sessionId":session_id,"written":true,"bytes":text.len()}))
    }

    pub(super) fn clipboard(&self, value: &Value, workspace: &Path) -> Result<Value, String> {
        self.clipboard_with_in(value, Some(workspace), |display, xauthority, request| {
            let session_id = &value["sessionId"];
            match request {
                Request::Read => {
                    let text = read(display, xauthority)?;
                    let kept = truncate(&text);
                    Ok(json!({"sessionId":session_id,"text":kept,"bytes":text.len(),"truncated":kept.len()<text.len()}))
                }
                Request::Write(text) => {
                    write(display, xauthority, text)?;
                    Ok(json!({"sessionId":session_id,"written":true,"bytes":text.len()}))
                }
            }
        })
    }

    #[cfg(test)]
    fn clipboard_with(
        &self,
        value: &Value,
        operation: impl FnOnce(&str, &Path, Request<'_>) -> Result<Value, String>,
    ) -> Result<Value, String> {
        self.clipboard_with_in(value, None, operation)
    }

    fn clipboard_with_in(
        &self,
        value: &Value,
        workspace: Option<&Path>,
        operation: impl FnOnce(&str, &Path, Request<'_>) -> Result<Value, String>,
    ) -> Result<Value, String> {
        let (session_id, request) = parse(value)?;
        {
            let guard = self
                .session
                .lock()
                .map_err(|_| "Desktop state unavailable")?;
            let session = guard
                .as_ref()
                .ok_or("No managed desktop session is running")?;
            if let Some(workspace) = workspace {
                let caller = workspace
                    .canonicalize()
                    .map_err(|error| error.to_string())?;
                let root = session
                    .workspace
                    .canonicalize()
                    .map_err(|error| error.to_string())?;
                if !caller.starts_with(root) {
                    return Err("Clipboard access requires the desktop workspace".into());
                }
            }
            if session.id != session_id {
                return Err(
                    "The managed desktop session changed; call desktop_status and observe again"
                        .into(),
                );
            }
            if matches!(request, Request::Write(_)) && session.lease != Lease::Agent {
                return Err("Desktop input lease is held by the other participant".into());
            }
            operation(
                &session.display,
                &session.directory.join("Xauthority"),
                request,
            )
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn large_clipboard_reads_keep_a_bounded_prefix_and_drain_the_pipe() {
        let data = vec![b'x'; MAX_CLIPBOARD_BYTES * 64];
        let mut source = std::io::Cursor::new(&data);
        let bytes = read_selection(&mut source).unwrap();
        assert_eq!(bytes.len(), MAX_CLIPBOARD_BYTES * 4);
        assert_eq!(source.position(), data.len() as u64);
        assert_eq!(
            truncate(std::str::from_utf8(&bytes).unwrap()).len(),
            MAX_CLIPBOARD_BYTES
        );
        assert!(read_selection(&mut std::io::empty()).unwrap().is_empty());
    }

    #[test]
    fn clipboard_rejects_unrelated_workspaces_before_reading() {
        let root = std::env::temp_dir().join(format!("gc-clipboard-scope-{}", std::process::id()));
        std::fs::create_dir_all(root.join("desktop/child")).unwrap();
        std::fs::create_dir(root.join("other")).unwrap();
        let desktop = super::super::tests::desktop_with_test_session(&root.join("desktop"), "s");
        let value = json!({"action":"read","sessionId":"s"});
        assert!(
            desktop
                .clipboard_with_in(&value, Some(&root.join("other")), |_, _, _| panic!(
                    "unrelated workspace read"
                ))
                .unwrap_err()
                .contains("workspace")
        );
        desktop
            .clipboard_with_in(&value, Some(&root.join("desktop/child")), |_, _, _| {
                Ok(json!({"text":""}))
            })
            .unwrap();
        assert!(
            desktop
                .clipboard_with_in(&value, Some(&root.join("missing")), |_, _, _| panic!(
                    "missing workspace read"
                ))
                .is_err()
        );
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn clipboard_holds_the_session_lease_across_the_write() {
        let desktop = super::super::tests::desktop_with_test_session(&std::env::temp_dir(), "s");
        let request = json!({"action":"write","sessionId":"s","text":"copy"});
        desktop
            .clipboard_with(&request, |_, _, _| {
                assert!(desktop.session.try_lock().is_err());
                Ok(json!({"written":true}))
            })
            .unwrap();
        desktop.session.lock().unwrap().as_mut().unwrap().lease = Lease::Human;
        assert!(
            desktop
                .clipboard_with(&request, |_, _, _| panic!("stale holder wrote"))
                .unwrap_err()
                .contains("lease")
        );
        assert!(
            desktop
                .clipboard_with(
                    &json!({"action":"read","sessionId":"stale"}),
                    |_, _, _| panic!("stale session read")
                )
                .is_err()
        );
        desktop
            .clipboard_with(&json!({"action":"read","sessionId":"s"}), |_, _, _| {
                Ok(json!({"text":""}))
            })
            .unwrap();
    }

    #[test]
    fn clipboard_arguments_are_closed_and_bounded() {
        assert!(parse(&json!({"action":"read","sessionId":"s"})).is_ok());
        assert!(parse(&json!({"action":"write","sessionId":"s","text":"a\tb\n"})).is_ok());
        let error = |value: Value| parse(&value).err().unwrap_or_default();
        assert!(error(json!({"action":"read"})).contains("desktop_status"));
        assert!(error(json!({"action":"copy","sessionId":"s"})).contains("`read` or `write`"));
        assert!(error(json!({"action":"write","sessionId":"s"})).contains("text is required"));
        assert!(error(json!({"action":"read","sessionId":"s","x":1})).contains("only action"));
        assert!(
            error(json!({"action":"write","sessionId":"s","text":"\u{7}"})).contains("control")
        );
        let long = "a".repeat(MAX_CLIPBOARD_BYTES + 1);
        assert!(
            error(json!({"action":"write","sessionId":"s","text":long})).contains("smaller parts")
        );
    }

    #[test]
    fn owner_paste_is_closed_bounded_and_larger_than_the_model_clipboard() {
        let text = "a".repeat(MAX_CLIPBOARD_BYTES + 1);
        assert!(parse_owner_paste(&json!({"sessionId":"s","text":text})).is_ok());
        let too_long = "a".repeat(MAX_OWNER_PASTE_BYTES + 1);
        assert!(
            parse_owner_paste(&json!({"sessionId":"s","text":too_long}))
                .err()
                .unwrap_or_default()
                .contains("limited")
        );
        assert!(
            parse_owner_paste(&json!({"sessionId":"s","text":"copy","action":"write"})).is_err()
        );
        assert!(parse_owner_paste(&json!({"sessionId":"s","text":""})).is_err());
        assert!(
            parse_owner_paste(&json!({"sessionId":"s","text":"\u{7}"}))
                .err()
                .unwrap_or_default()
                .contains("control")
        );
    }

    #[test]
    fn owner_paste_bypasses_agent_lease_but_not_read_only_posture() {
        let desktop = super::super::tests::desktop_with_test_session(&std::env::temp_dir(), "s");
        let request = json!({"sessionId":"s","text":"owner paste"});
        desktop.session.lock().unwrap().as_mut().unwrap().lease = Lease::Human;
        match desktop.owner_clipboard_write(&request) {
            Ok(_) => {}
            Err(error) => assert!(
                !error.contains("lease"),
                "owner paste must not depend on the Core agent lease: {error}"
            ),
        }
        desktop.session.lock().unwrap().as_mut().unwrap().lease = Lease::ReadOnly;
        assert!(
            desktop
                .owner_clipboard_write(&request)
                .unwrap_err()
                .contains("read-only")
        );
    }

    #[test]
    fn clipboard_reads_truncate_on_a_char_boundary() {
        let text = format!("{}é", "a".repeat(MAX_CLIPBOARD_BYTES - 1));
        assert_eq!(truncate(&text).len(), MAX_CLIPBOARD_BYTES - 1);
        assert_eq!(truncate("short"), "short");
    }
}

/// Opt-in with `GLASS_E2E=1`; needs `Xvfb` and `xclip`.
#[cfg(test)]
mod xvfb_tests {
    use super::*;

    struct Xvfb(std::process::Child);

    impl Drop for Xvfb {
        fn drop(&mut self) {
            let _ = self.0.kill();
            let _ = self.0.wait();
        }
    }

    fn start_xvfb() -> (Xvfb, String) {
        let number = 940 + std::process::id() % 50;
        let display = format!(":{number}");
        let child = Command::new("Xvfb")
            .args([
                display.as_str(),
                "-nolisten",
                "tcp",
                "-screen",
                "0",
                "640x480x24",
            ])
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .expect("Xvfb must be installed for GLASS_E2E desktop tests");
        let socket = format!("/tmp/.X11-unix/X{number}");
        let deadline = Instant::now() + Duration::from_secs(10);
        while !Path::new(&socket).exists() {
            assert!(Instant::now() < deadline, "Xvfb did not start on {display}");
            std::thread::sleep(Duration::from_millis(50));
        }
        (Xvfb(child), display)
    }

    #[test]
    fn clipboard_round_trips_on_a_virtual_x11_display() {
        if std::env::var_os("GLASS_E2E").is_none() {
            return;
        }
        let (_xvfb, display) = start_xvfb();
        let xauthority = Path::new("/nonexistent-xauthority");
        assert_eq!(read(&display, xauthority).unwrap(), "");
        let text = "Quarterly report\nline two\tcol";
        write(&display, xauthority, text).unwrap();
        assert_eq!(read(&display, xauthority).unwrap(), text);
        write(&display, xauthority, "replaced").unwrap();
        assert_eq!(read(&display, xauthority).unwrap(), "replaced");
    }

    /// Drives the real manager path when a managed desktop is already running
    /// (for example after `gc desktop quick`); skipped otherwise.
    #[test]
    fn clipboard_tool_reaches_a_running_managed_desktop() {
        if std::env::var_os("GLASS_E2E").is_none() || !crate::desktop::service_running() {
            return;
        }
        let status = Desktop::agent_status().unwrap();
        let Some(session_id) = status["sessionId"].as_str() else {
            return;
        };
        let workspace = Path::new(status["workspaceRoot"].as_str().unwrap());
        assert_eq!(status["displayServer"], "x11");
        let written = Desktop::agent_clipboard(
            &json!({"action":"write","sessionId":session_id,"text":"from the agent"}),
            workspace,
        )
        .unwrap();
        assert_eq!(written["written"], true);
        let read =
            Desktop::agent_clipboard(&json!({"action":"read","sessionId":session_id}), workspace)
                .unwrap();
        assert_eq!(read["text"], "from the agent");
        let stale =
            Desktop::agent_clipboard(&json!({"action":"read","sessionId":"stale"}), workspace)
                .err()
                .unwrap_or_default();
        assert!(stale.contains("session changed"), "{stale}");
        eprintln!("desktop_clipboard verified on managed session {session_id}");
    }
}
