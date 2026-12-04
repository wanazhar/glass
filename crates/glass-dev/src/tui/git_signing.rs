//! Native signer settings, release tag forms and verification badges.
use super::state::DevTuiState;
use crate::git::signing::{Action, Config, Plan, Verification};
use crossterm::event::{KeyCode, KeyModifiers};
use std::{
    collections::BTreeMap,
    sync::mpsc::{Receiver, TryRecvError},
};
pub(super) enum Request {
    Load,
    Prepare(Action),
    Apply(Plan),
    Verify(String),
}
pub(super) enum Response {
    Loaded(Config),
    Prepared(Plan),
    Applied(String),
    Verified(Verification),
}
pub(super) fn execute(
    ws: &mut crate::workspace::DevelopmentWorkspace,
    request: Request,
) -> Result<Response, String> {
    let git = ws.git().ok_or("Git unavailable")?;
    match request {
        Request::Load => git.signing_config().map(Response::Loaded),
        Request::Prepare(action) => git.prepare_signing(action).map(Response::Prepared),
        Request::Apply(plan) => git.apply_signing(&plan).map(Response::Applied),
        Request::Verify(target) => git.verify_signature(&target).map(Response::Verified),
    }
    .map_err(|e| e.to_string())
}
#[derive(Clone, Copy, Default, PartialEq, Eq)]
pub(super) enum Mode {
    #[default]
    Settings,
    Tag,
    Verify,
}
#[derive(Default)]
pub(super) struct View {
    pub open: bool,
    pub requested: bool,
    pub verified: BTreeMap<String, String>,
    pending: Option<Receiver<Result<Response, String>>>,
    mode: Mode,
    fields: Vec<String>,
    field: usize,
    plan: Option<Plan>,
    notice: String,
    detail: String,
    scroll: usize,
}
impl View {
    fn labels(&self) -> Vec<&'static str> {
        match self.mode {
            Mode::Settings => vec![
                "Signing format (ssh / openpgp)",
                "Signing key path or key ID",
                "SSH allowed signers file",
                "Sign commits",
                "Sign tags",
            ],
            Mode::Tag => vec!["Tag name", "Target commit", "Release message", "Sign tag"],
            Mode::Verify => vec!["Commit or annotated tag"],
        }
    }
}
impl DevTuiState {
    pub(super) fn open_git_signing(&mut self, mode: Mode) {
        let target = if self.git_history.open {
            self.git_history
                .data
                .as_ref()
                .and_then(|d| {
                    self.git_history
                        .commit_indices()
                        .get(self.git_history.selection)
                        .and_then(|i| d.commits.get(*i))
                })
                .map(|c| c.id.clone())
        } else {
            None
        }
        .unwrap_or("HEAD".into());
        let v = &mut self.git_signing;
        v.open = true;
        v.mode = mode;
        v.plan = None;
        v.field = 0;
        v.detail.clear();
        v.notice.clear();
        v.scroll = 0;
        v.fields = match mode {
            Mode::Settings => vec![String::new(); 5],
            Mode::Tag => vec![String::new(), target, String::new(), "false".into()],
            Mode::Verify => vec![target],
        };
        v.requested = mode != Mode::Verify;
    }
    pub(super) fn poll_git_signing(&mut self, worker: &super::snapshot::SnapshotWorker) -> bool {
        let v = &mut self.git_signing;
        if let Some(rx) = &v.pending {
            let response = match rx.try_recv() {
                Ok(r) => r,
                Err(TryRecvError::Empty) => return false,
                Err(_) => Err("Signing worker stopped".into()),
            };
            v.pending = None;
            match response {
                Ok(Response::Loaded(c)) => {
                    if v.mode == Mode::Settings {
                        v.fields = vec![
                            c.format,
                            c.key,
                            c.allowed,
                            c.commits.to_string(),
                            c.tags.to_string(),
                        ];
                    } else if v.mode == Mode::Tag {
                        v.fields[3] = c.tags.to_string();
                    }
                }
                Ok(Response::Prepared(p)) => v.plan = Some(p),
                Ok(Response::Applied(msg)) => {
                    v.open = false;
                    v.plan = None;
                    v.verified.clear();
                    self.status = msg;
                    worker.request_refresh();
                }
                Ok(Response::Verified(value)) => {
                    if v.verified.len() >= 256 {
                        v.verified.clear();
                    }
                    v.notice = format!("Last check: {} · {}", value.label, value.id);
                    v.verified.insert(value.id, value.label);
                    v.detail = value.detail;
                    v.scroll = 0;
                }
                Err(e) => {
                    v.notice = e;
                    v.plan = None;
                }
            }
            return true;
        }
        if v.open && v.requested {
            v.requested = false;
            match worker.git_signing(Request::Load) {
                Ok(rx) => v.pending = Some(rx),
                Err(e) => v.notice = e,
            }
            return true;
        }
        false
    }
}
fn boolean(text: &str) -> Result<bool, String> {
    match text.trim() {
        "true" => Ok(true),
        "false" => Ok(false),
        _ => Err("Enter true or false for signing switches".into()),
    }
}
pub(super) fn key(
    state: &mut DevTuiState,
    worker: &super::snapshot::SnapshotWorker,
    code: KeyCode,
    modifiers: KeyModifiers,
) {
    let v = &mut state.git_signing;
    if v.pending.is_some() {
        return;
    }
    let mut request = None;
    if let Some(plan) = &v.plan {
        match code {
            KeyCode::Char('y') => request = Some(Request::Apply(plan.clone())),
            KeyCode::Esc => v.plan = None,
            KeyCode::PageDown => v.scroll = v.scroll.saturating_add(10),
            KeyCode::PageUp => v.scroll = v.scroll.saturating_sub(10),
            _ => {}
        }
    } else {
        if matches!(
            code,
            KeyCode::Tab | KeyCode::BackTab | KeyCode::Backspace | KeyCode::Char(_)
        ) {
            v.scroll = 0;
        }
        match code {
            KeyCode::Esc => v.open = false,
            KeyCode::Tab => v.field = (v.field + 1) % v.fields.len().max(1),
            KeyCode::BackTab => {
                v.field = (v.field + v.fields.len().saturating_sub(1)) % v.fields.len().max(1)
            }
            KeyCode::Char('u') if modifiers.contains(KeyModifiers::CONTROL) => {
                if let Some(text) = v.fields.get_mut(v.field) {
                    text.clear();
                }
            }
            KeyCode::Backspace => {
                if let Some(text) = v.fields.get_mut(v.field) {
                    text.pop();
                }
            }
            KeyCode::PageDown => v.scroll = v.scroll.saturating_add(10),
            KeyCode::PageUp => v.scroll = v.scroll.saturating_sub(10),
            KeyCode::Char(c)
                if !c.is_control()
                    && !modifiers.intersects(KeyModifiers::CONTROL | KeyModifiers::ALT) =>
            {
                if let Some(text) = v.fields.get_mut(v.field)
                    && text.len() + c.len_utf8() <= 65536
                {
                    text.push(c);
                }
            }
            KeyCode::Enter => {
                let result = (|| -> Result<Request, String> {
                    Ok(match v.mode {
                        Mode::Settings => Request::Prepare(Action::Configure(Config {
                            format: v.fields[0].clone(),
                            key: v.fields[1].clone(),
                            allowed: v.fields[2].clone(),
                            commits: boolean(&v.fields[3])?,
                            tags: boolean(&v.fields[4])?,
                        })),
                        Mode::Tag => Request::Prepare(Action::Tag {
                            name: v.fields[0].clone(),
                            target: v.fields[1].clone(),
                            message: v.fields[2].clone(),
                            signed: boolean(&v.fields[3])?,
                        }),
                        Mode::Verify => Request::Verify(v.fields[0].clone()),
                    })
                })();
                match result {
                    Ok(r) => request = Some(r),
                    Err(e) => v.notice = e,
                }
            }
            _ => {}
        }
    }
    if let Some(request) = request {
        match worker.git_signing(request) {
            Ok(rx) => v.pending = Some(rx),
            Err(e) => v.notice = e,
        }
    }
}
pub(super) fn paste(state: &mut DevTuiState, text: &str) {
    let v = &mut state.git_signing;
    if v.pending.is_none()
        && v.plan.is_none()
        && let Some(value) = v.fields.get_mut(v.field)
        && value.len() + text.len() <= 65536
        && !text.contains('\0')
    {
        value.push_str(text);
    }
}
pub(super) fn render(
    frame: &mut ratatui::Frame<'_>,
    state: &DevTuiState,
    area: ratatui::layout::Rect,
) {
    let v = &state.git_signing;
    let mut body = Vec::new();
    let mut focus = None;
    if let Some(plan) = &v.plan {
        body.extend(plan.description.lines().map(str::to_owned));
    } else {
        let title = match v.mode {
            Mode::Settings => "Repository signer settings",
            Mode::Tag => "Create annotated / signed release tag",
            Mode::Verify => "Verify a commit or annotated tag",
        };
        let fields: Vec<_> = v
            .labels()
            .iter()
            .zip(&v.fields)
            .map(|(label, value)| (*label, value.clone()))
            .collect();
        let (rows, field) = super::repository_manager::form_body(title, &fields, v.field, area);
        body = rows;
        focus = Some(field);
        body.extend(v.detail.lines().map(str::to_owned));
    }
    let draw = if focus.is_some() && v.scroll == 0 {
        super::repository_manager::draw_focused
    } else {
        super::repository_manager::draw
    };
    draw(
        frame,
        area,
        if area.height < 16 {
            match v.mode {
                Mode::Settings => " SIGNING ",
                Mode::Tag => " RELEASE TAG ",
                Mode::Verify => " VERIFY SIGNATURE ",
            }
        } else {
            " SIGNING AND RELEASE TAGS "
        },
        body,
        vec![
            v.notice.clone(),
            if v.pending.is_some() {
                "Working…".into()
            } else if v.plan.is_some() {
                "y apply · PgUp/PgDn review · Esc cancel".into()
            } else if area.height < 16 {
                "Tab field · Enter review/verify · Esc".into()
            } else {
                "Tab fields · Ctrl-U clear · Enter review/verify · PgUp/PgDn details · Esc".into()
            },
        ],
        if v.scroll == 0 {
            focus.unwrap_or(0)
        } else {
            v.scroll
        },
    );
}
