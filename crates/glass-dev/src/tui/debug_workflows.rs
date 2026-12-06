//! Reviewed process attachment, session restart and run-to-cursor.
use super::{code_debug::Stop, state::DevTuiState};
use crate::{
    customization::DapServerConfig,
    debugger::{DebugAdapterConfig, ProfileStop},
};
use crossterm::event::KeyCode;
use std::{
    sync::mpsc::{Receiver, TryRecvError},
    time::Duration,
};
#[derive(Clone)]
pub(super) struct Process {
    pid: u32,
    name: String,
    detail: String,
    stamp: String,
}
fn process_label(process: &Process) -> String {
    format!(
        "PID {} · {} · {} · start {}",
        process.pid, process.name, process.detail, process.stamp
    )
}
fn process(pid: u32) -> Result<Process, String> {
    #[cfg(target_os = "linux")]
    {
        use std::os::unix::fs::MetadataExt;
        let path = std::path::PathBuf::from(format!("/proc/{pid}"));
        if std::fs::metadata(&path).map_err(|e| e.to_string())?.uid() != unsafe { libc::getuid() } {
            return Err("Choose a process owned by the current user".into());
        }
        let stat = std::fs::read_to_string(path.join("stat")).map_err(|e| e.to_string())?;
        let start = stat
            .rsplit_once(')')
            .and_then(|(_, s)| s.split_whitespace().nth(19))
            .ok_or("Process identity unavailable")?;
        let name = std::fs::read_to_string(path.join("comm"))
            .map_err(|e| e.to_string())?
            .chars()
            .filter(|c| !c.is_control())
            .take(128)
            .collect();
        let detail = std::fs::read(path.join("cmdline"))
            .ok()
            .map(|bytes| {
                bytes
                    .split(|b| *b == 0)
                    .filter(|part| !part.is_empty())
                    .map(|part| String::from_utf8_lossy(part).into_owned())
                    .collect::<Vec<_>>()
                    .join(" ")
            })
            .filter(|cmdline| !cmdline.trim().is_empty())
            .or_else(|| {
                std::fs::read_link(path.join("exe"))
                    .ok()
                    .map(|exe| exe.display().to_string())
            })
            .unwrap_or_else(|| "command identity unavailable".into())
            .chars()
            .filter(|c| !c.is_control())
            .take(240)
            .collect();
        Ok(Process {
            pid,
            name,
            detail,
            stamp: start.into(),
        })
    }
    #[cfg(not(target_os = "linux"))]
    {
        let _ = pid;
        Err("Process attachment picker currently requires Linux process identities".into())
    }
}
fn processes() -> Vec<Process> {
    let mut rows = Vec::new();
    if let Ok(entries) = std::fs::read_dir("/proc") {
        for entry in entries.flatten().take(8192) {
            if let Some(pid) = entry
                .file_name()
                .to_str()
                .and_then(|n| n.parse::<u32>().ok())
                .filter(|p| *p != std::process::id())
                && let Ok(p) = process(pid)
            {
                rows.push(p);
            }
            if rows.len() >= 512 {
                break;
            }
        }
    }
    rows.sort_by_key(|p| p.pid);
    rows
}
#[derive(Clone)]
pub(super) enum Plan {
    Attach {
        profile: String,
        config: DapServerConfig,
        process: Process,
    },
    Restart {
        session: String,
        pid: u32,
        stop: Option<ProfileStop>,
    },
    Run {
        stop: Stop,
        path: String,
        source: String,
        line: u32,
    },
}
pub(super) enum Request {
    Load,
    Attach(String, Process),
    AttachPid(String, u32),
    Restart(String, u32),
    Run(Stop, String, u32),
    Apply(Plan),
}
pub(super) enum Response {
    Loaded(Box<(Vec<String>, Vec<Process>)>),
    Prepared(Box<Plan>),
    Applied(String),
}
fn checked<'a>(
    ws: &'a mut crate::workspace::DevelopmentWorkspace,
    name: &str,
    pid: u32,
    stop: Option<ProfileStop>,
) -> Result<&'a mut crate::debugger::DebuggerSession, String> {
    let d = ws.debugger_mut(name).map_err(|e| e.to_string())?;
    d.profile_frame().map_err(|e| e.to_string())?;
    if d.adapter_pid() != pid || d.profile_stop() != stop {
        return Err("Debugger context changed; prepare the action again".into());
    }
    Ok(d)
}
pub(super) fn execute(
    ws: &mut crate::workspace::DevelopmentWorkspace,
    request: Request,
) -> Result<Response, String> {
    match request {
        Request::Load => Ok(Response::Loaded(Box::new((
            ws.customization().config().dap.keys().cloned().collect(),
            processes(),
        )))),
        Request::AttachPid(profile, pid) => execute(ws, Request::Attach(profile, process(pid)?)),
        Request::Attach(profile, target) => {
            if process(target.pid)?.stamp != target.stamp {
                return Err("Selected process exited or its PID was reused".into());
            }
            let config = ws
                .customization()
                .config()
                .dap
                .get(&profile)
                .cloned()
                .ok_or("DAP profile unavailable")?;
            Ok(Response::Prepared(Box::new(Plan::Attach {
                profile,
                config,
                process: target,
            })))
        }
        Request::Restart(session, pid) => {
            let d = ws.debugger_mut(&session).map_err(|e| e.to_string())?;
            d.profile_frame().map_err(|e| e.to_string())?;
            if d.adapter_pid() != pid || d.advanced_capabilities()["supportsRestartRequest"] != true
            {
                return Err("Selected adapter changed or does not support restart".into());
            }
            Ok(Response::Prepared(Box::new(Plan::Restart {
                session,
                pid,
                stop: d.profile_stop(),
            })))
        }
        Request::Run(stop, path, line) => {
            checked(ws, &stop.session, stop.pid, Some(stop.event))?;
            let p = ws.project();
            let source = p.read_file_snapshot(&path).map_err(|e| e.to_string())?;
            if p.buffer(&path).is_some_and(|b| b.dirty)
                || line == 0
                || line as usize > source.split('\n').count()
            {
                return Err("Run to cursor requires a saved source line".into());
            }
            Ok(Response::Prepared(Box::new(Plan::Run {
                stop,
                path,
                source,
                line,
            })))
        }
        Request::Apply(plan) => match plan {
            Plan::Attach {
                profile,
                config,
                process: target,
            } => {
                if process(target.pid)?.stamp != target.stamp {
                    return Err("Selected process exited or its PID was reused".into());
                }
                if ws
                    .customization()
                    .config()
                    .dap
                    .get(&profile)
                    .map(serde_json::to_value)
                    .transpose()
                    .map_err(|e| e.to_string())?
                    != Some(serde_json::to_value(&config).map_err(|e| e.to_string())?)
                {
                    return Err("DAP configuration changed".into());
                }
                let mut adapter = DebugAdapterConfig::new(config.command, config.args);
                if let Some(address) = config.tcp_address {
                    adapter = adapter.with_tcp(
                        address
                            .parse()
                            .map_err(|_| "Invalid DAP loopback address")?,
                        Duration::from_millis(config.connect_timeout_ms),
                    );
                }
                let options = ws.project().debug_options().map_err(|e| e.to_string())?;
                let points = ws
                    .project()
                    .saved_breakpoints()
                    .map_err(|e| e.to_string())?
                    .into_iter()
                    .map(|(path, lines)| {
                        let values = lines
                            .into_iter()
                            .map(|line| {
                                options
                                    .breakpoints
                                    .get(&path)
                                    .and_then(|p| p.get(&line))
                                    .cloned()
                                    .unwrap_or_default()
                                    .breakpoint(line)
                            })
                            .collect();
                        (ws.project().root().join(path), values)
                    })
                    .collect();
                let mut args = config.attach.unwrap_or_else(|| serde_json::json!({}));
                if !args.is_object() {
                    return Err("DAP attach configuration must be a JSON object".into());
                }
                args["processId"] = serde_json::json!(target.pid);
                ws.start_debugger(&profile, &adapter, Duration::from_secs(15))
                    .map_err(|e| e.to_string())?;
                let result = (|| {
                    let d = ws.debugger_mut(&profile)?;
                    d.prepare_advanced(crate::debugger::advanced::Settings {
                        functions: options.functions,
                        exceptions: options.exceptions,
                    })?;
                    d.attach_profile(args, points, config.follow_source)
                })();
                if let Err(e) = result {
                    let _ = ws.stop_debugger(&profile);
                    return Err(format!("Attach failed: {e}"));
                }
                Ok(Response::Applied(format!(
                    "Attached {profile} to process {}",
                    target.pid
                )))
            }
            Plan::Restart { session, pid, stop } => {
                checked(ws, &session, pid, stop)?
                    .restart_profile()
                    .map_err(|e| e.to_string())?;
                Ok(Response::Applied(format!(
                    "Restarted debug session {session}"
                )))
            }
            Plan::Run {
                stop,
                path,
                source,
                line,
            } => {
                if ws
                    .project()
                    .read_file_snapshot(&path)
                    .map_err(|e| e.to_string())?
                    != source
                    || ws.project().buffer(&path).is_some_and(|b| b.dirty)
                {
                    return Err("Run-to-cursor source changed".into());
                }
                let absolute = ws.project().root().join(&path);
                checked(ws, &stop.session, stop.pid, Some(stop.event))?
                    .run_to_cursor(stop.event, &absolute, line)
                    .map_err(|e| e.to_string())?;
                Ok(Response::Applied(format!(
                    "Running to {path}:{line} · temporary breakpoint restores at the next stop"
                )))
            }
        },
    }
}
#[derive(Default)]
pub(super) struct View {
    pub open: bool,
    pub action: Option<&'static str>,
    pending: Option<Receiver<Result<Response, String>>>,
    profiles: Vec<String>,
    processes: Vec<Process>,
    profile: usize,
    selection: usize,
    filter: String,
    filtering: bool,
    plan: Option<Plan>,
    notice: String,
}
impl View {
    fn rows(&self) -> Vec<&Process> {
        self.processes
            .iter()
            .filter(|p| {
                format!("{} {}", p.pid, p.name)
                    .to_lowercase()
                    .contains(&self.filter.to_lowercase())
            })
            .collect()
    }
}
impl DevTuiState {
    pub(super) fn open_debug_workflow(&mut self, action: &'static str) {
        self.debug_workflows.open = true;
        self.debug_workflows.action = Some(action);
        self.debug_workflows.plan = None;
    }
    pub(super) fn poll_debug_workflows(
        &mut self,
        worker: &super::snapshot::SnapshotWorker,
    ) -> bool {
        let v = &mut self.debug_workflows;
        if let Some(rx) = &v.pending {
            let response = match rx.try_recv() {
                Ok(r) => r,
                Err(TryRecvError::Empty) => return false,
                Err(_) => Err("Debugger worker stopped".into()),
            };
            v.pending = None;
            match response {
                Ok(Response::Loaded(loaded)) => {
                    let (profiles, processes) = *loaded;
                    v.profiles = profiles;
                    v.processes = processes;
                    v.selection = 0;
                }
                Ok(Response::Prepared(plan)) => v.plan = Some(*plan),
                Ok(Response::Applied(message)) => {
                    v.plan = None;
                    v.open = false;
                    self.status = message;
                    worker.request_refresh();
                }
                Err(e) => v.notice = e,
            }
            return true;
        }
        if let Some(action) = v.action.take() {
            let request = match action {
                "attach" => Request::Load,
                "restart" => {
                    let Some((session, pid)) = self.active_debug_adapter() else {
                        self.debug_workflows.notice =
                            "Choose a running or stopped debug session".into();
                        return true;
                    };
                    Request::Restart(session, pid)
                }
                _ => {
                    let Some(stop) = self.code_debug_stop().cloned() else {
                        self.debug_workflows.notice =
                            "Run to cursor requires a stopped debug profile".into();
                        return true;
                    };
                    Request::Run(
                        stop,
                        self.focused_editor_path.clone(),
                        self.focused_editor_line,
                    )
                }
            };
            match worker.debug_workflows(request) {
                Ok(rx) => self.debug_workflows.pending = Some(rx),
                Err(e) => self.debug_workflows.notice = e,
            }
            return true;
        }
        false
    }
}
pub(super) fn key(
    state: &mut DevTuiState,
    worker: &super::snapshot::SnapshotWorker,
    code: KeyCode,
) {
    let v = &mut state.debug_workflows;
    if v.pending.is_some() {
        return;
    }
    if v.filtering {
        match code {
            KeyCode::Esc | KeyCode::Enter => v.filtering = false,
            KeyCode::Backspace => {
                v.filter.pop();
                v.selection = 0;
            }
            KeyCode::Char(c) if !c.is_control() && v.filter.len() < 256 => {
                v.filter.push(c);
                v.selection = 0;
            }
            _ => {}
        }
        return;
    }
    let request = if let Some(plan) = &v.plan {
        match code {
            KeyCode::Char('y') => Some(Request::Apply(plan.clone())),
            KeyCode::Esc => {
                v.plan = None;
                None
            }
            _ => None,
        }
    } else {
        match code {
            KeyCode::Esc => {
                v.open = false;
                None
            }
            KeyCode::Char('/') => {
                v.filtering = true;
                None
            }
            KeyCode::Tab => {
                v.profile = (v.profile + 1) % v.profiles.len().max(1);
                None
            }
            KeyCode::Up | KeyCode::Char('k') => {
                v.selection = v.selection.saturating_sub(1);
                None
            }
            KeyCode::Down | KeyCode::Char('j') => {
                v.selection = (v.selection + 1).min(v.rows().len().saturating_sub(1));
                None
            }
            KeyCode::Char('r') => Some(Request::Load),
            KeyCode::Enter => v.profiles.get(v.profile).and_then(|profile| {
                if let Ok(pid) = v.filter.parse::<u32>() {
                    Some(Request::AttachPid(profile.clone(), pid))
                } else {
                    v.rows()
                        .get(v.selection)
                        .map(|p| Request::Attach(profile.clone(), (*p).clone()))
                }
            }),
            _ => None,
        }
    };
    if let Some(request) = request {
        match worker.debug_workflows(request) {
            Ok(rx) => v.pending = Some(rx),
            Err(e) => v.notice = e,
        }
    }
}
pub(super) fn render(
    frame: &mut ratatui::Frame<'_>,
    state: &DevTuiState,
    area: ratatui::layout::Rect,
) {
    let v = &state.debug_workflows;
    let mut body = Vec::new();
    if let Some(plan) = &v.plan {
        body.push(match plan {
            Plan::Attach {
                profile, process, ..
            } => format!("Attach {profile} to {}", process_label(process)),
            Plan::Restart { session, .. } => format!("Restart debug session {session}"),
            Plan::Run { path, line, .. } => format!("Run to {path}:{line}"),
        });
        body.push("Review this debugger action · y apply · Esc cancel".into());
    } else {
        body.push(format!(
            "DAP profile: {} · Tab changes profile",
            v.profiles
                .get(v.profile)
                .map_or("no configured profiles", String::as_str)
        ));
        body.push(format!(
            "Filter: {}{}",
            v.filter,
            if v.filtering { " [typing]" } else { "" }
        ));
        let visible = usize::from(area.height.saturating_sub(10)).max(1);
        for (i, p) in v
            .rows()
            .iter()
            .enumerate()
            .skip(v.selection.saturating_sub(visible - 1))
            .take(visible)
        {
            body.push(format!(
                "{} {}",
                if i == v.selection { "›" } else { " " },
                process_label(p)
            ));
        }
    }
    super::repository_manager::draw(
        frame,
        area,
        " DEBUG WORKFLOWS ",
        body,
        vec![
            v.notice.clone(),
            if v.pending.is_some() {
                "Debugger request in progress…".into()
            } else if v.plan.is_some() {
                "y apply · Esc cancel".into()
            } else {
                "/ name or exact PID · Enter review attach · Tab profile · r refresh · Esc".into()
            },
        ],
        0,
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn process_labels_expose_command_identity_and_start_stamp() {
        let process = Process {
            pid: 4242,
            name: "python".into(),
            detail: "python /srv/api.py --port 8000".into(),
            stamp: "99120".into(),
        };
        let label = process_label(&process);
        assert!(label.contains("python /srv/api.py"), "{label}");
        assert!(label.contains("start 99120"), "{label}");
        assert!(label.contains("PID 4242"), "{label}");
    }
}
