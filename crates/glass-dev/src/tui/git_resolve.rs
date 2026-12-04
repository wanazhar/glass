//! File-level conflict resolution complements text region editing.
use super::state::DevTuiState;
use crate::git::whole_conflict::Plan;
use crossterm::event::{KeyCode, KeyModifiers};
use std::sync::mpsc::{Receiver, TryRecvError};
pub(super) enum Request {
    Prepare(String, u8, String),
    Apply(Plan),
}
pub(super) enum Response {
    Prepared(Plan),
    Applied(String),
}
pub(super) fn execute(
    ws: &mut crate::workspace::DevelopmentWorkspace,
    request: Request,
) -> Result<Response, String> {
    let (paths, operation) = match &request {
        Request::Prepare(path, _, dest) => (vec![path.as_str(), dest.as_str()], "preview"),
        Request::Apply(p) => (vec![p.path.as_str(), p.destination.as_str()], "apply"),
    };
    if ws
        .project()
        .buffers()
        .any(|b| b.dirty && paths.contains(&b.path.as_str()))
    {
        return Err(format!(
            "Save or discard the selected Code buffers before {operation}"
        ));
    }
    let git = ws.git().ok_or("Git unavailable")?;
    match request {
        Request::Prepare(path, choice, dest) => git
            .prepare_whole_conflict(&path, choice, &dest)
            .map(Response::Prepared),
        Request::Apply(plan) => git.apply_whole_conflict(&plan).map(Response::Applied),
    }
    .map_err(|e| e.to_string())
}
#[derive(Default)]
pub(super) struct View {
    pub open: bool,
    path: String,
    destination: String,
    editing: bool,
    choice: u8,
    pending: Option<Receiver<Result<Response, String>>>,
    plan: Option<Plan>,
    notice: String,
}
impl DevTuiState {
    pub(super) fn open_git_resolve(&mut self) {
        let path = if self.git_recovery.open {
            self.git_recovery.data.as_ref().and_then(|d| d.path.clone())
        } else {
            self.selected_git_entry().map(|e| e.path.clone())
        };
        let Some(path) = path else {
            self.status = "Select a conflicted file".into();
            return;
        };
        self.git_resolve = View {
            open: true,
            destination: path.clone(),
            path,
            choice: 2,
            ..Default::default()
        };
    }
    pub(super) fn poll_git_resolve(&mut self, worker: &super::snapshot::SnapshotWorker) -> bool {
        let v = &mut self.git_resolve;
        let Some(rx) = &v.pending else {
            return false;
        };
        let response = match rx.try_recv() {
            Ok(r) => r,
            Err(TryRecvError::Empty) => return false,
            Err(_) => Err("Conflict worker stopped".into()),
        };
        v.pending = None;
        match response {
            Ok(Response::Prepared(p)) => v.plan = Some(p),
            Ok(Response::Applied(msg)) => {
                v.open = false;
                v.plan = None;
                self.status = msg;
                self.git_recovery.refresh = true;
                worker.request_refresh();
            }
            Err(e) => {
                v.notice = e;
                v.plan = None;
            }
        }
        true
    }
}
pub(super) fn key(
    state: &mut DevTuiState,
    worker: &super::snapshot::SnapshotWorker,
    code: KeyCode,
    modifiers: KeyModifiers,
) {
    let v = &mut state.git_resolve;
    if v.pending.is_some() {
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
    } else if v.editing {
        match code {
            KeyCode::Esc | KeyCode::Tab | KeyCode::Enter => {
                v.editing = false;
                None
            }
            KeyCode::Char('u') if modifiers.contains(KeyModifiers::CONTROL) => {
                v.destination.clear();
                None
            }
            KeyCode::Backspace => {
                v.destination.pop();
                None
            }
            KeyCode::Char(c) if !c.is_control() && v.destination.len() + c.len_utf8() <= 4096 => {
                v.destination.push(c);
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
            KeyCode::Tab => {
                v.editing = true;
                None
            }
            KeyCode::Char('2') => {
                v.choice = 2;
                None
            }
            KeyCode::Char('3') => {
                v.choice = 3;
                None
            }
            KeyCode::Char('d') => {
                v.choice = 0;
                None
            }
            KeyCode::Enter => Some(Request::Prepare(
                v.path.clone(),
                v.choice,
                v.destination.clone(),
            )),
            _ => None,
        }
    };
    if let Some(request) = request {
        match worker.git_resolve(request) {
            Ok(rx) => v.pending = Some(rx),
            Err(e) => v.notice = e,
        }
    }
}
pub(super) fn paste(state: &mut DevTuiState, text: &str) {
    let v = &mut state.git_resolve;
    if v.editing && v.destination.len() + text.len() <= 4096 && !text.chars().any(char::is_control)
    {
        v.destination.push_str(text);
    }
}
pub(super) fn render(
    frame: &mut ratatui::Frame<'_>,
    state: &DevTuiState,
    area: ratatui::layout::Rect,
) {
    let v = &state.git_resolve;
    let mut focus = None;
    let body = if let Some(plan) = &v.plan {
        plan.description.lines().map(str::to_owned).collect()
    } else {
        let choice = match v.choice {
            2 => "ours (stage 2)",
            3 => "theirs (stage 3)",
            _ => "delete",
        };
        let fields = vec![
            ("Conflict".into(), v.path.clone()),
            ("Choice".into(), choice.into()),
            ("Destination".into(), v.destination.clone()),
        ];
        let (mut rows, field) = super::repository_manager::form_body(
            "Resolve whole conflict",
            &fields,
            if v.editing { 2 } else { 1 },
            area,
        );
        focus = Some(field);
        if area.height >= 16 {
            rows.push("A missing file on the chosen side resolves as deletion.".into());
        }
        rows
    };
    let draw = if focus.is_some() {
        super::repository_manager::draw_focused
    } else {
        super::repository_manager::draw
    };
    draw(
        frame,
        area,
        " WHOLE-FILE CONFLICT ",
        body,
        vec![
            v.notice.clone(),
            if v.pending.is_some() {
                "Working…".into()
            } else if v.plan.is_some() {
                "y apply and stage · Esc cancel".into()
            } else {
                "2 ours · 3 theirs · d deletion · Tab rename destination · Enter review · Esc"
                    .into()
            },
        ],
        focus.unwrap_or(0),
    );
}
