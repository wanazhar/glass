//! Reviewed advanced debugger settings and live data breakpoints.
use super::code_debug::Stop;
use crate::debugger::advanced::{DataPoint, Settings};
use serde_json::Value;
use std::sync::{
    Arc,
    mpsc::{Receiver, TryRecvError},
};
#[derive(Clone)]
pub(super) enum Action {
    Log {
        path: String,
        line: u32,
        message: String,
    },
    Functions(Vec<String>),
    Exceptions(Vec<String>),
    Data(Vec<DataPoint>),
}
#[derive(Clone)]
pub(super) struct Plan {
    action: Action,
    stamp: String,
    stop: Option<Stop>,
    description: String,
}
pub(super) enum Request {
    Load(Option<Stop>),
    Prepare(Action, Option<Stop>),
    Apply(Arc<Plan>),
}
pub(super) struct Snapshot {
    options: crate::debug_options::Options,
    capabilities: Value,
    data: Vec<DataPoint>,
}
pub(super) enum Response {
    Loaded(Snapshot),
    Prepared(Arc<Plan>),
    Applied(String),
}
#[derive(Clone, Copy, Default)]
enum Pane {
    #[default]
    Log,
    Functions,
    Exceptions,
    Data,
}
impl Pane {
    fn next(self) -> Self {
        match self {
            Self::Log => Self::Functions,
            Self::Functions => Self::Exceptions,
            Self::Exceptions => Self::Data,
            Self::Data => Self::Log,
        }
    }
    fn label(self) -> &'static str {
        match self {
            Self::Log => "Logpoints",
            Self::Functions => "Functions",
            Self::Exceptions => "Exceptions",
            Self::Data => "Data",
        }
    }
}
struct Form {
    values: Vec<(&'static str, String)>,
    field: usize,
}
#[derive(Default)]
pub(super) struct View {
    pub open: bool,
    pub requested: bool,
    pending: Option<Receiver<Result<Response, String>>>,
    snapshot: Option<Snapshot>,
    stop: Option<Stop>,
    pane: Pane,
    selection: usize,
    form: Option<Form>,
    plan: Option<Arc<Plan>>,
    notice: Option<String>,
}
fn stamp(options: &crate::debug_options::Options) -> String {
    crate::git::diff_fingerprint(&serde_json::to_string(options).unwrap_or_default())
}
fn stopped<'a>(
    ws: &'a mut crate::workspace::DevelopmentWorkspace,
    stop: &Stop,
) -> Result<&'a mut crate::debugger::DebuggerSession, String> {
    let d = ws.debugger_mut(&stop.session).map_err(|e| e.to_string())?;
    d.profile_frame().map_err(|e| e.to_string())?;
    if d.adapter_pid() != stop.pid || d.profile_stop() != Some(stop.event) {
        return Err("Stopped debugger frame changed. Reopen advanced breakpoints.".into());
    }
    Ok(d)
}
fn top_frame(d: &mut crate::debugger::DebuggerSession, stop: &Stop) -> Result<i64, String> {
    d.stack_trace(stop.event.thread_id)
        .map_err(|e| e.to_string())?["stackFrames"]
        .get(0)
        .and_then(|f| f["id"].as_i64())
        .filter(|id| *id > 0)
        .ok_or("Stopped thread has no source frame".into())
}
fn load(
    ws: &mut crate::workspace::DevelopmentWorkspace,
    stop: Option<&Stop>,
) -> Result<Snapshot, String> {
    let options = ws.project().debug_options().map_err(|e| e.to_string())?;
    let (capabilities, data) = if let Some(stop) = stop {
        let d = stopped(ws, stop)?;
        (d.advanced_capabilities(), d.data_points.clone())
    } else {
        (Value::Null, Vec::new())
    };
    Ok(Snapshot {
        options,
        capabilities,
        data,
    })
}
pub(super) fn execute(
    ws: &mut crate::workspace::DevelopmentWorkspace,
    request: Request,
) -> Result<Response, String> {
    match request {
        Request::Load(stop) => load(ws, stop.as_ref()).map(Response::Loaded),
        Request::Prepare(action, stop) => {
            let s = load(ws, stop.as_ref())?;
            let description = match &action {
                Action::Log {
                    path,
                    line,
                    message,
                } => {
                    let b = ws
                        .project()
                        .buffer(path)
                        .ok_or("Open the logpoint source")?;
                    if b.dirty || b.cursor_line != *line {
                        return Err(
                            "Save the source and keep its cursor on the logpoint line".into()
                        );
                    }
                    let mut c = s
                        .options
                        .breakpoints
                        .get(path)
                        .and_then(|rows| rows.get(line))
                        .cloned()
                        .unwrap_or_default();
                    c.log_message = (!message.is_empty()).then(|| message.clone());
                    if let Some(stop) = &stop {
                        stopped(ws, stop)?
                            .validate_source_breakpoints(&[c.breakpoint(*line)])
                            .map_err(|e| e.to_string())?;
                    }
                    format!(
                        "{} logpoint at {path}:{line}\n{message}",
                        if message.is_empty() {
                            "Remove log message from"
                        } else {
                            "Set"
                        }
                    )
                }
                Action::Functions(names) => {
                    let settings = Settings {
                        functions: names.clone(),
                        exceptions: s.options.exceptions.clone(),
                    };
                    if let Some(stop) = &stop {
                        stopped(ws, stop)?
                            .validate_advanced(&settings)
                            .map_err(|e| e.to_string())?;
                    }
                    format!("Replace function breakpoints:\n{}", names.join("\n"))
                }
                Action::Exceptions(filters) => {
                    let stop = stop
                        .as_ref()
                        .ok_or("Open a stopped adapter to choose its exception filters")?;
                    let settings = Settings {
                        functions: s.options.functions.clone(),
                        exceptions: Some(filters.clone()),
                    };
                    stopped(ws, stop)?
                        .validate_advanced(&settings)
                        .map_err(|e| e.to_string())?;
                    format!("Use these exception filters:\n{}", filters.join("\n"))
                }
                Action::Data(points) => {
                    let stop = stop
                        .as_ref()
                        .ok_or("Data breakpoints require a stopped adapter")?;
                    let d = stopped(ws, stop)?;
                    let mut descriptions = Vec::new();
                    for p in points {
                        let frame = top_frame(d, stop)?;
                        let info = d
                            .data_info(&p.expression, frame, &p.access)
                            .map_err(|e| e.to_string())?;
                        descriptions.push(format!(
                            "{} · {} · {}",
                            p.expression,
                            p.access,
                            info["description"].as_str().unwrap_or_default()
                        ));
                    }
                    format!(
                        "Replace the live data breakpoint set ({}):\n{}\nData IDs are resolved in this stopped frame and are not saved for relaunch.",
                        points.len(),
                        descriptions.join("\n")
                    )
                }
            };
            Ok(Response::Prepared(Arc::new(Plan {
                action,
                stamp: stamp(&s.options),
                stop,
                description,
            })))
        }
        Request::Apply(plan) => {
            let options = ws.project().debug_options().map_err(|e| e.to_string())?;
            if stamp(&options) != plan.stamp {
                return Err("Debug settings changed. Review again.".into());
            }
            if let Some(stop) = &plan.stop {
                stopped(ws, stop)?;
            }
            match &plan.action {
                Action::Log {
                    path,
                    line,
                    message,
                } => {
                    let mut conditions = options
                        .breakpoints
                        .get(path)
                        .and_then(|rows| rows.get(line))
                        .cloned()
                        .unwrap_or_default();
                    conditions.log_message = (!message.is_empty()).then(|| message.clone());
                    let saved = ws
                        .project()
                        .set_breakpoint_conditions(path, *line, conditions)
                        .map_err(|e| e.to_string())?;
                    if let Some(stop) = &plan.stop {
                        let absolute = ws.project().root().join(path);
                        let lines = ws
                            .project()
                            .saved_breakpoints()
                            .map_err(|e| e.to_string())?
                            .get(path)
                            .into_iter()
                            .flatten()
                            .map(|line| {
                                saved
                                    .breakpoints
                                    .get(path)
                                    .and_then(|lines| lines.get(line))
                                    .cloned()
                                    .unwrap_or_default()
                                    .breakpoint(*line)
                            })
                            .collect::<Vec<_>>();
                        let result = stopped(ws, stop)?
                            .set_source_breakpoints(&absolute, &lines)
                            .map_err(|e| format!("Logpoint saved; live update failed: {e}"))?;
                        return Ok(Response::Applied(format!(
                            "Logpoint saved · adapter verification {}",
                            result["breakpoints"]
                        )));
                    }
                }
                Action::Functions(names) => {
                    let settings = Settings {
                        functions: names.clone(),
                        exceptions: options.exceptions.clone(),
                    };
                    let verification = if let Some(stop) = &plan.stop {
                        Some(
                            stopped(ws, stop)?
                                .apply_advanced(&settings)
                                .map_err(|e| e.to_string())?,
                        )
                    } else {
                        None
                    };
                    ws.project()
                        .set_advanced_debug_settings(settings)
                        .map_err(|e| e.to_string())?;
                    return Ok(Response::Applied(format!(
                        "Advanced breakpoints saved · {}",
                        verification.map_or("applies on next launch".into(), |v| format!(
                            "adapter verification {v}"
                        ))
                    )));
                }
                Action::Exceptions(filters) => {
                    let settings = Settings {
                        functions: options.functions.clone(),
                        exceptions: Some(filters.clone()),
                    };
                    let stop = plan.stop.as_ref().ok_or("Adapter unavailable")?;
                    let verification = stopped(ws, stop)?
                        .apply_advanced(&settings)
                        .map_err(|e| e.to_string())?;
                    ws.project()
                        .set_advanced_debug_settings(settings)
                        .map_err(|e| e.to_string())?;
                    return Ok(Response::Applied(format!(
                        "Exception filters saved · adapter verification {verification}"
                    )));
                }
                Action::Data(points) => {
                    let stop = plan.stop.as_ref().ok_or("Adapter unavailable")?;
                    let result = stopped(ws, stop)?
                        .apply_data(points, stop.event.thread_id, stop.event)
                        .map_err(|e| e.to_string())?;
                    return Ok(Response::Applied(format!(
                        "Data breakpoints updated · verification {}",
                        result["breakpoints"]
                    )));
                }
            }
            Ok(Response::Applied(
                "Advanced breakpoints saved · settings also apply on next profile launch".into(),
            ))
        }
    }
}
impl super::state::DevTuiState {
    pub(super) fn open_debug_advanced(&mut self) {
        self.debug_advanced.open = true;
        self.debug_advanced.requested = true;
        self.debug_advanced.stop = self.code_debug_stop().cloned();
        self.debug_advanced.plan = None;
        self.debug_advanced.form = None;
    }
    fn queue_debug_advanced(&mut self, worker: &super::snapshot::SnapshotWorker, request: Request) {
        match worker.debug_advanced(request) {
            Ok(rx) => self.debug_advanced.pending = Some(rx),
            Err(e) => self.debug_advanced.notice = Some(e),
        }
    }
    pub(super) fn poll_debug_advanced(&mut self, worker: &super::snapshot::SnapshotWorker) -> bool {
        let v = &mut self.debug_advanced;
        if v.requested && v.pending.is_none() {
            v.requested = false;
            let stop = v.stop.clone();
            self.queue_debug_advanced(worker, Request::Load(stop));
            return true;
        }
        let Some(rx) = &v.pending else {
            return false;
        };
        let result = match rx.try_recv() {
            Ok(r) => r,
            Err(TryRecvError::Empty) => return false,
            Err(_) => Err("Debugger worker stopped".into()),
        };
        v.pending = None;
        match result {
            Ok(Response::Loaded(s)) => v.snapshot = Some(s),
            Ok(Response::Prepared(p)) => {
                v.plan = Some(p);
                v.notice = None;
            }
            Ok(Response::Applied(message)) => {
                v.notice = Some(message);
                v.form = None;
                v.plan = None;
                v.requested = true;
            }
            Err(e) => {
                v.notice = Some(e);
                v.plan = None;
            }
        }
        true
    }
}
pub(super) fn key(
    state: &mut super::state::DevTuiState,
    worker: &super::snapshot::SnapshotWorker,
    code: crossterm::event::KeyCode,
    mods: crossterm::event::KeyModifiers,
) {
    use crossterm::event::{KeyCode, KeyModifiers};
    let v = &mut state.debug_advanced;
    if v.pending.is_some() {
        return;
    }
    if let Some(plan) = v.plan.clone() {
        match code {
            KeyCode::Esc | KeyCode::Char('n') => v.plan = None,
            KeyCode::Char('y') => state.queue_debug_advanced(worker, Request::Apply(plan)),
            _ => {}
        }
        return;
    }
    let Some(s) = &v.snapshot else {
        if code == KeyCode::Esc {
            v.open = false;
        }
        return;
    };
    let mut action = None;
    if let Some(form) = &mut v.form {
        match code {
            KeyCode::Esc => v.form = None,
            KeyCode::Tab => form.field = (form.field + 1) % form.values.len(),
            KeyCode::BackTab => {
                form.field = (form.field + form.values.len() - 1) % form.values.len()
            }
            KeyCode::Char('u') if mods == KeyModifiers::CONTROL => {
                form.values[form.field].1.clear()
            }
            KeyCode::Backspace => {
                form.values[form.field].1.pop();
            }
            KeyCode::Enter => {
                let text = form.values[0].1.clone();
                action = match v.pane {
                    Pane::Log => Some(Action::Log {
                        path: state.focused_editor_path.clone(),
                        line: state.focused_editor_line,
                        message: text,
                    }),
                    Pane::Functions => {
                        let mut names = s.options.functions.clone();
                        if !names.contains(&text) {
                            names.push(text);
                        }
                        Some(Action::Functions(names))
                    }
                    Pane::Data => {
                        let mut points = s.data.clone();
                        points.push(DataPoint {
                            expression: text,
                            access: form.values[1].1.clone(),
                        });
                        Some(Action::Data(points))
                    }
                    Pane::Exceptions => None,
                };
            }
            KeyCode::Char(c)
                if !c.is_control() && (mods.is_empty() || mods == KeyModifiers::SHIFT) =>
            {
                let text = &mut form.values[form.field].1;
                if text.len() + c.len_utf8() <= 512 {
                    text.push(c);
                }
            }
            _ => {}
        }
    } else {
        match code {
            KeyCode::Esc => v.open = false,
            KeyCode::Tab => {
                v.pane = v.pane.next();
                v.selection = 0;
            }
            KeyCode::Char('r') => v.requested = true,
            KeyCode::Up | KeyCode::Char('k') => v.selection = v.selection.saturating_sub(1),
            KeyCode::Down | KeyCode::Char('j') => {
                let len = match v.pane {
                    Pane::Functions => s.options.functions.len(),
                    Pane::Exceptions => s.capabilities["exceptionBreakpointFilters"]
                        .as_array()
                        .map_or(0, Vec::len),
                    Pane::Data => s.data.len(),
                    Pane::Log => 1,
                };
                v.selection = (v.selection + 1).min(len.saturating_sub(1));
            }
            KeyCode::Char('n') => {
                let values = match v.pane {
                    Pane::Log => vec![(
                        "Log message",
                        s.options
                            .breakpoints
                            .get(&state.focused_editor_path)
                            .and_then(|rows| rows.get(&state.focused_editor_line))
                            .and_then(|c| c.log_message.clone())
                            .unwrap_or_default(),
                    )],
                    Pane::Functions => vec![("Function name", String::new())],
                    Pane::Data => vec![("Expression", String::new()), ("Access", "write".into())],
                    Pane::Exceptions => return,
                };
                v.form = Some(Form { values, field: 0 });
            }
            KeyCode::Char('d') => {
                action = match v.pane {
                    Pane::Functions => {
                        let mut names = s.options.functions.clone();
                        if v.selection < names.len() {
                            names.remove(v.selection);
                        }
                        Some(Action::Functions(names))
                    }
                    Pane::Data => {
                        let mut points = s.data.clone();
                        if v.selection < points.len() {
                            points.remove(v.selection);
                        }
                        Some(Action::Data(points))
                    }
                    Pane::Log => Some(Action::Log {
                        path: state.focused_editor_path.clone(),
                        line: state.focused_editor_line,
                        message: String::new(),
                    }),
                    _ => None,
                };
            }
            KeyCode::Enter | KeyCode::Char(' ') if matches!(v.pane, Pane::Exceptions) => {
                if let Some(filter) = s.capabilities["exceptionBreakpointFilters"]
                    .as_array()
                    .and_then(|r| r.get(v.selection))
                    .and_then(|r| r["filter"].as_str())
                {
                    let mut filters = s.options.exceptions.clone().unwrap_or_default();
                    if filters.iter().any(|f| f == filter) {
                        filters.retain(|f| f != filter);
                    } else {
                        filters.push(filter.into());
                    }
                    action = Some(Action::Exceptions(filters));
                }
            }
            _ => {}
        }
    }
    if let Some(action) = action {
        let stop = state.debug_advanced.stop.clone();
        state.queue_debug_advanced(worker, Request::Prepare(action, stop));
    }
}
pub(super) fn paste(state: &mut super::state::DevTuiState, text: &str) {
    let v = &mut state.debug_advanced;
    if v.pending.is_none()
        && v.plan.is_none()
        && let Some(form) = &mut v.form
    {
        let value = &mut form.values[form.field].1;
        for c in text.chars().filter(|c| !c.is_control()) {
            if value.len() + c.len_utf8() <= 512 {
                value.push(c);
            }
        }
    }
}
fn capability_note(pane: Pane, capabilities: &Value, stopped: bool) -> String {
    match pane {
        Pane::Log => {
            if stopped && capabilities["supportsLogPoints"] == false {
                "Adapter limitation: logpoints are not supported by this adapter".into()
            } else if stopped {
                "Logpoint messages are emitted without stopping execution".into()
            } else {
                "No stopped adapter · logpoint text is saved for the next launch".into()
            }
        }
        Pane::Functions => {
            if stopped && capabilities["supportsFunctionBreakpoints"] == false {
                "Adapter limitation: function breakpoints are not supported".into()
            } else {
                "Function breakpoints pause when a named function is entered".into()
            }
        }
        Pane::Exceptions => {
            if !stopped {
                "Exception filters require a stopped adapter".into()
            } else if capabilities["exceptionBreakpointFilters"]
                .as_array()
                .is_none_or(|f| f.is_empty())
            {
                "Adapter limitation: it exposes no exception filters".into()
            } else {
                "Enabled exception filters pause when matching exceptions are raised".into()
            }
        }
        Pane::Data => {
            if !stopped {
                "Data breakpoints require a stopped adapter".into()
            } else if capabilities["supportsDataBreakpoints"] != true {
                "Adapter limitation: data breakpoints are not supported".into()
            } else {
                "Data breakpoints pause when the selected value is read or written".into()
            }
        }
    }
}
fn empty_note(pane: Pane, capabilities: &Value, stopped: bool) -> String {
    match pane {
        Pane::Log => "No logpoint message at the current source line".into(),
        Pane::Functions if stopped && capabilities["supportsFunctionBreakpoints"] == false => {
            "No function breakpoints: this adapter does not support them".into()
        }
        Pane::Functions => "No function breakpoints configured".into(),
        Pane::Exceptions if !stopped => {
            "No exception filters: attach and stop before choosing them".into()
        }
        Pane::Exceptions => "No exception filters exposed by this adapter".into(),
        Pane::Data if !stopped => "No data breakpoints: stop the program first".into(),
        Pane::Data if capabilities["supportsDataBreakpoints"] != true => {
            "No data breakpoints: this adapter does not support them".into()
        }
        Pane::Data => "No live data breakpoints configured".into(),
    }
}
pub(super) fn render(
    frame: &mut ratatui::Frame<'_>,
    state: &super::state::DevTuiState,
    area: ratatui::layout::Rect,
) {
    let v = &state.debug_advanced;
    let mut body = vec![
        format!(
            "Logpoints · Functions · Exceptions · Data   [{}]",
            v.pane.label()
        ),
        v.stop.as_ref().map_or(
            "No stopped adapter · logpoints/functions save for next launch".into(),
            |s| {
                format!(
                    "Stopped adapter {} · PID {} · thread {} · data uses top frame",
                    s.session, s.pid, s.event.thread_id
                )
            },
        ),
    ];
    body.push(capability_note(
        v.pane,
        &v.snapshot
            .as_ref()
            .map_or(Value::Null, |s| s.capabilities.clone()),
        v.stop.is_some(),
    ));
    let mut footer=vec!["Tab section · n add/edit · d remove · Enter toggle exception · j/k select · r reload · Esc".into()];
    if let Some(plan) = &v.plan {
        body.extend(plan.description.lines().map(str::to_owned));
        footer = vec!["Apply these debugger changes? y confirm · n/Esc cancel".into()];
    } else if let Some(form) = &v.form {
        for (i, (label, text)) in form.values.iter().enumerate() {
            body.push(format!(
                "{} {label}: {text}",
                if i == form.field { "›" } else { " " }
            ));
        }
        footer = vec!["Tab field · Ctrl-U clear · Enter review · Esc cancel".into()];
    } else if let Some(s) = &v.snapshot {
        let rows: Vec<String> = match v.pane {
            Pane::Log => vec![format!(
                "{}:{} · {}",
                state.focused_editor_path,
                state.focused_editor_line,
                s.options
                    .breakpoints
                    .get(&state.focused_editor_path)
                    .and_then(|r| r.get(&state.focused_editor_line))
                    .and_then(|c| c.log_message.as_deref())
                    .unwrap_or("No log message")
            )],
            Pane::Functions => s.options.functions.clone(),
            Pane::Exceptions => s.capabilities["exceptionBreakpointFilters"]
                .as_array()
                .into_iter()
                .flatten()
                .map(|r| {
                    format!(
                        "[{}] {}{}{}",
                        if s.options.exceptions.as_ref().is_some_and(|filters| filters
                            .iter()
                            .any(|f| Some(f.as_str()) == r["filter"].as_str()))
                        {
                            "x"
                        } else {
                            " "
                        },
                        r["label"].as_str().unwrap_or_default(),
                        r["description"].as_str().map_or_else(String::new, |d| {
                            if d.is_empty() {
                                String::new()
                            } else {
                                format!(" — {d}")
                            }
                        }),
                        if r["default"].as_bool() == Some(true) {
                            " · adapter default"
                        } else {
                            ""
                        }
                    )
                })
                .collect(),
            Pane::Data => s
                .data
                .iter()
                .map(|p| format!("{} · {}", p.expression, p.access))
                .collect(),
        };
        let available = usize::from(area.height).saturating_sub(11).max(1);
        for (i, row) in rows
            .iter()
            .enumerate()
            .skip(v.selection.saturating_sub(available - 1))
            .take(available)
        {
            body.push(format!(
                "{} {row}",
                if i == v.selection { "›" } else { " " }
            ));
        }
        if rows.is_empty() {
            body.push(empty_note(v.pane, &s.capabilities, v.stop.is_some()));
        }
    }
    if v.pending.is_some() {
        footer.insert(0, "Loading debugger…".into());
    }
    if let Some(e) = &v.notice {
        footer.insert(0, e.clone());
    }
    super::repository_manager::draw(frame, area, " ADVANCED BREAKPOINTS ", body, footer, 0);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn capability_notes_explain_unsupported_operations_directly() {
        let capabilities = serde_json::json!({
            "supportsDataBreakpoints": false,
            "supportsFunctionBreakpoints": false,
            "exceptionBreakpointFilters": []
        });
        assert!(capability_note(Pane::Data, &capabilities, true).contains("not supported"));
        assert!(empty_note(Pane::Data, &capabilities, true).contains("does not support"));
        assert!(
            capability_note(Pane::Exceptions, &capabilities, true).contains("no exception filters")
        );
        let supported = serde_json::json!({"supportsDataBreakpoints": true});
        assert!(capability_note(Pane::Data, &supported, true).contains("read or written"));
    }
}
