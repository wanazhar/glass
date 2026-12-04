//! File/hunk selection and reviewed stash lifecycle actions.
use super::state::DevTuiState;
use crate::git::{
    GitStash, GitStatusEntry,
    selective_stash::{Action, Plan},
};
use crossterm::event::{KeyCode, KeyModifiers};
use std::{
    collections::BTreeSet,
    sync::mpsc::{Receiver, TryRecvError},
};
pub(super) enum Request {
    Load,
    Hunks(String),
    Prepare(Action, Option<String>),
    Apply(Plan),
}
pub(super) enum Response {
    Loaded(Vec<GitStatusEntry>, Vec<GitStash>),
    Hunks(String, String),
    Prepared(Plan),
    Applied(String, bool),
}
pub(super) fn execute(
    ws: &mut crate::workspace::DevelopmentWorkspace,
    request: Request,
) -> Result<Response, String> {
    if !matches!(request, Request::Load | Request::Hunks(_))
        && ws.project().buffers().any(|b| b.dirty)
    {
        return Err("Save Code buffers before changing stashes".into());
    }
    let git = ws.git().ok_or("Git unavailable")?;
    match request {
        Request::Load => Ok(Response::Loaded(
            git.stash_files().map_err(|e| e.to_string())?,
            git.stash_entries().map_err(|e| e.to_string())?,
        )),
        Request::Hunks(path) => Ok(Response::Hunks(
            path.clone(),
            git.stash_hunk_diff(&path).map_err(|e| e.to_string())?,
        )),
        Request::Prepare(action, expected) => {
            if let (
                Action::Create {
                    paths,
                    hunks: Some(_),
                    ..
                },
                Some(diff),
            ) = (&action, expected)
                && git
                    .stash_hunk_diff(paths.first().ok_or("Select a stash file")?)
                    .map_err(|e| e.to_string())?
                    != diff
            {
                return Err("Selected hunks changed; reload the file".into());
            }
            git.prepare_selective_stash(action)
                .map(Response::Prepared)
                .map_err(|e| e.to_string())
        }
        Request::Apply(plan) => git
            .apply_selective_stash(&plan)
            .map(|(msg, conflicts)| Response::Applied(msg, conflicts))
            .map_err(|e| e.to_string()),
    }
}
#[derive(Default, PartialEq, Eq)]
enum Pane {
    #[default]
    Files,
    Hunks,
    Stashes,
}
#[derive(Default)]
pub(super) struct View {
    pub open: bool,
    pub requested: bool,
    pending: Option<Receiver<Result<Response, String>>>,
    files: Vec<GitStatusEntry>,
    stashes: Vec<GitStash>,
    pane: Pane,
    selection: usize,
    chosen: BTreeSet<String>,
    hunks: BTreeSet<usize>,
    path: String,
    diff: String,
    keep: bool,
    message: String,
    editing: bool,
    plan: Option<Plan>,
    notice: String,
    scroll: usize,
}
impl DevTuiState {
    pub(super) fn open_selective_stash(&mut self) {
        self.selective_stash.open = true;
        self.selective_stash.requested = true;
        self.selective_stash.keep = true;
    }
    pub(super) fn poll_selective_stash(
        &mut self,
        worker: &super::snapshot::SnapshotWorker,
    ) -> bool {
        let v = &mut self.selective_stash;
        if let Some(rx) = &v.pending {
            let response = match rx.try_recv() {
                Ok(r) => r,
                Err(TryRecvError::Empty) => return false,
                Err(_) => Err("Stash worker stopped".into()),
            };
            v.pending = None;
            match response {
                Ok(Response::Loaded(files, stashes)) => {
                    v.files = files;
                    v.stashes = stashes;
                    v.selection = 0;
                    v.chosen.retain(|p| v.files.iter().any(|e| &e.path == p));
                }
                Ok(Response::Hunks(path, diff)) => {
                    v.path = path;
                    v.diff = diff;
                    v.hunks.clear();
                    v.selection = 0;
                    v.pane = Pane::Hunks;
                }
                Ok(Response::Prepared(plan)) => {
                    v.plan = Some(plan);
                    v.scroll = 0;
                }
                Ok(Response::Applied(msg, conflicts)) => {
                    v.notice = msg;
                    v.plan = None;
                    v.requested = true;
                    v.chosen.clear();
                    v.hunks.clear();
                    v.pane = Pane::Files;
                    worker.request_refresh();
                    if conflicts {
                        v.open = false;
                        self.git_recovery.open = true;
                        self.git_recovery.refresh = true;
                    }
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
            match worker.selective_stash(Request::Load) {
                Ok(rx) => v.pending = Some(rx),
                Err(e) => v.notice = e,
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
    modifiers: KeyModifiers,
) {
    let v = &mut state.selective_stash;
    if v.pending.is_some() {
        return;
    }
    if v.editing {
        match code {
            KeyCode::Enter | KeyCode::Esc => v.editing = false,
            KeyCode::Char('u') if modifiers.contains(KeyModifiers::CONTROL) => v.message.clear(),
            KeyCode::Backspace => {
                v.message.pop();
            }
            KeyCode::Char(c) if !c.is_control() && v.message.len() + c.len_utf8() <= 1024 => {
                v.message.push(c)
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
            KeyCode::PageDown => {
                v.scroll = v.scroll.saturating_add(10);
                None
            }
            KeyCode::PageUp => {
                v.scroll = v.scroll.saturating_sub(10);
                None
            }
            _ => None,
        }
    } else {
        let count = match v.pane {
            Pane::Files => v.files.len(),
            Pane::Stashes => v.stashes.len(),
            Pane::Hunks => crate::git::git_hunks(&v.diff).len(),
        };
        match code {
            KeyCode::Esc => {
                v.open = false;
                None
            }
            KeyCode::Tab => {
                v.pane = if v.pane == Pane::Files {
                    Pane::Stashes
                } else {
                    Pane::Files
                };
                v.selection = 0;
                None
            }
            KeyCode::Up | KeyCode::Char('k') => {
                v.selection = v.selection.saturating_sub(1);
                None
            }
            KeyCode::Down | KeyCode::Char('j') => {
                v.selection = (v.selection + 1).min(count.saturating_sub(1));
                None
            }
            KeyCode::Char(' ') => {
                match v.pane {
                    Pane::Files => {
                        if let Some(file) = v.files.get(v.selection)
                            && !v.chosen.remove(&file.path)
                        {
                            v.chosen.insert(file.path.clone());
                        }
                    }
                    Pane::Hunks if !v.hunks.remove(&v.selection) => {
                        v.hunks.insert(v.selection);
                    }
                    _ => {}
                }
                None
            }
            KeyCode::Char('K') if v.pane == Pane::Files => {
                v.keep = !v.keep;
                None
            }
            KeyCode::Char('m') if v.pane != Pane::Stashes => {
                v.editing = true;
                None
            }
            KeyCode::Char('h') if v.pane == Pane::Files => v
                .files
                .get(v.selection)
                .map(|e| Request::Hunks(e.path.clone())),
            KeyCode::Char('r') => Some(Request::Load),
            KeyCode::Enter if v.pane != Pane::Stashes => {
                let (paths, hunks, expected) = if v.pane == Pane::Hunks {
                    (
                        vec![v.path.clone()],
                        Some(v.hunks.iter().copied().collect()),
                        Some(v.diff.clone()),
                    )
                } else {
                    (v.chosen.iter().cloned().collect(), None, None)
                };
                Some(Request::Prepare(
                    Action::Create {
                        paths,
                        hunks,
                        message: v.message.clone(),
                        keep_index: if v.pane == Pane::Hunks { true } else { v.keep },
                    },
                    expected,
                ))
            }
            KeyCode::Char(action @ ('a' | 'p' | 'd')) if v.pane == Pane::Stashes => {
                v.stashes.get(v.selection).map(|s| {
                    Request::Prepare(
                        if action == 'd' {
                            Action::Drop(s.id.clone())
                        } else {
                            Action::Restore {
                                id: s.id.clone(),
                                pop: action == 'p',
                            }
                        },
                        None,
                    )
                })
            }
            _ => None,
        }
    };
    if let Some(request) = request {
        match worker.selective_stash(request) {
            Ok(rx) => v.pending = Some(rx),
            Err(e) => v.notice = e,
        }
    }
}
pub(super) fn paste(state: &mut DevTuiState, text: &str) {
    let v = &mut state.selective_stash;
    if v.editing && v.message.len() + text.len() <= 1024 && !text.contains('\0') {
        v.message.push_str(text);
    }
}
pub(super) fn render(
    frame: &mut ratatui::Frame<'_>,
    state: &DevTuiState,
    area: ratatui::layout::Rect,
) {
    let v = &state.selective_stash;
    let mut body = Vec::new();
    let mut focus = None;
    if let Some(plan) = &v.plan {
        body.extend(plan.description.lines().map(str::to_owned));
    } else {
        body.push(format!(
            "[{}] · Keep staged changes: {} · Message: {}{}",
            match v.pane {
                Pane::Files => "Files",
                Pane::Hunks => "Hunks",
                Pane::Stashes => "Stashes",
            },
            if v.pane == Pane::Hunks { true } else { v.keep },
            v.message,
            if v.editing { " [editing]" } else { "" }
        ));
        let rows: Vec<_> = match v.pane {
            Pane::Files => v
                .files
                .iter()
                .map(|e| {
                    format!(
                        "[{}] {}{}",
                        if v.chosen.contains(&e.path) { "x" } else { " " },
                        e.path,
                        if e.untracked { " (untracked)" } else { "" }
                    )
                })
                .collect(),
            Pane::Stashes => v
                .stashes
                .iter()
                .map(|s| format!("{} · {} · {}", s.reference, &s.id[..12], s.subject))
                .collect(),
            Pane::Hunks => crate::git::git_hunks(&v.diff)
                .iter()
                .enumerate()
                .map(|(i, r)| {
                    format!(
                        "[{}] {}",
                        if v.hunks.contains(&i) { "x" } else { " " },
                        v.diff[r.clone()]
                            .lines()
                            .take(4)
                            .collect::<Vec<_>>()
                            .join(" | ")
                    )
                })
                .collect(),
        };
        let visible = usize::from(area.height.saturating_sub(10)).max(1);
        for (i, row) in rows
            .iter()
            .enumerate()
            .skip(v.selection.saturating_sub(visible - 1))
            .take(visible)
        {
            if i == v.selection {
                focus = Some(body.len());
            }
            body.push(format!(
                "{} {row}",
                if i == v.selection { "›" } else { " " }
            ));
        }
    }
    let draw = if focus.is_some() {
        super::repository_manager::draw_focused
    } else {
        super::repository_manager::draw
    };
    draw(
        frame,
        area,
        " SELECTIVE STASH ",
        body,
        vec![
            v.notice.clone(),
            if v.pending.is_some() {
                "Working…".into()
            } else if v.plan.is_some() {
                "y apply · PgUp/PgDn review · Esc cancel".into()
            } else if v.pane == Pane::Stashes {
                "a apply · p pop · d drop · Tab files · Esc".into()
            } else {
                "Space select · h hunks · Enter review stash · K keep index · m message · Tab stashes · Esc".into()
            },
        ],
        if v.plan.is_some() {
            v.scroll
        } else {
            focus.unwrap_or(0)
        },
    );
}
