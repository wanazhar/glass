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
                if v.pane == Pane::Hunks {
                    v.scroll = 0;
                }
                None
            }
            KeyCode::Down | KeyCode::Char('j') => {
                v.selection = (v.selection + 1).min(count.saturating_sub(1));
                if v.pane == Pane::Hunks {
                    v.scroll = 0;
                }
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
            KeyCode::PageDown if v.pane == Pane::Hunks => {
                v.scroll = v.scroll.saturating_add(5);
                None
            }
            KeyCode::PageUp if v.pane == Pane::Hunks => {
                v.scroll = v.scroll.saturating_sub(5);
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
fn render_hunks(frame: &mut ratatui::Frame<'_>, v: &View, area: ratatui::layout::Rect) {
    use ratatui::{
        layout::{Constraint, Direction, Layout},
        style::Style,
        text::Line,
        widgets::{Clear, Paragraph},
    };
    let colors = glass_tui::theme::workspace::colors();
    let block = glass_tui::theme::workspace::pane(" SELECTIVE STASH · HUNKS ");
    let inner = block.inner(area);
    frame.render_widget(Clear, area);
    frame.render_widget(block, area);
    let list_height = (inner.height / 3).clamp(2, 6);
    let rows = Layout::default()
        .direction(Direction::Vertical)
        .constraints([
            Constraint::Length(2),
            Constraint::Length(list_height),
            Constraint::Min(3),
            Constraint::Length(1),
        ])
        .split(inner);
    let ranges = crate::git::git_hunks(&v.diff);
    let header = vec![
        Line::from(format!(
            "{} · chosen {}/{} · keep {}",
            v.path,
            v.hunks.len(),
            ranges.len(),
            if v.keep { "on" } else { "off" }
        ))
        .style(Style::default().fg(colors.accent_bright)),
        Line::from("Space choose · full selected hunk below · PgUp/PgDn read")
            .style(Style::default().fg(colors.muted)),
    ];
    frame.render_widget(Paragraph::new(header), rows[0]);
    let visible = usize::from(rows[1].height).max(1);
    let start = v.selection.saturating_sub(visible.saturating_sub(1));
    let mut list = Vec::new();
    for (index, range) in ranges.iter().enumerate().skip(start).take(visible) {
        let first = v.diff[range.clone()].lines().next().unwrap_or("hunk");
        list.push(
            Line::from(format!(
                "{} [{}] {}",
                if index == v.selection { "›" } else { " " },
                if v.hunks.contains(&index) { "x" } else { " " },
                first
            ))
            .style(if index == v.selection {
                Style::default()
                    .fg(colors.accent_bright)
                    .bg(colors.selection)
            } else {
                Style::default().fg(colors.text)
            }),
        );
    }
    frame.render_widget(Paragraph::new(list), rows[1]);
    let detail = ranges.get(v.selection).map_or_else(
        || "No hunk selected".into(),
        |range| v.diff[range.clone()].to_owned(),
    );
    let text = super::file_view::render_diff_wrapped(&v.path, &detail, rows[2].width);
    let mut detail_lines = vec![
        Line::from(format!(
            "FULL HUNK {}/{} · scroll {}",
            v.selection + 1,
            ranges.len(),
            v.scroll
        ))
        .style(Style::default().fg(colors.core)),
    ];
    detail_lines.extend(text.lines);
    frame.render_widget(
        Paragraph::new(detail_lines).scroll((v.scroll.min(u16::MAX as usize) as u16, 0)),
        rows[2],
    );
    frame.render_widget(
        Paragraph::new(Line::from(if v.pending.is_some() {
            "Working…"
        } else {
            "Enter review stash · m message · Tab stashes · Esc"
        }))
        .style(Style::default().fg(colors.muted)),
        rows[3],
    );
}

pub(super) fn render(
    frame: &mut ratatui::Frame<'_>,
    state: &DevTuiState,
    area: ratatui::layout::Rect,
) {
    let v = &state.selective_stash;
    if v.plan.is_none() && v.pane == Pane::Hunks {
        render_hunks(frame, v, area);
        return;
    }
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

#[cfg(test)]
mod tests {
    use super::*;
    use ratatui::{Terminal, backend::TestBackend};

    fn long_diff() -> String {
        let mut diff = String::from(
            "diff --git a/src/service.py b/src/service.py\nindex 1111111..2222222 100644\n--- a/src/service.py\n+++ b/src/service.py\n@@ -1,30 +1,30 @@\n",
        );
        for line in 1..=30 {
            diff.push_str(&format!("+changed invoice line {line}\n"));
        }
        diff
    }

    #[test]
    fn selective_stash_hunk_detail_scrolls_through_a_thirty_line_hunk() {
        let root =
            std::env::temp_dir().join(format!("glass-dev-selective-stash-{}", std::process::id()));
        std::fs::create_dir_all(&root).unwrap();
        std::fs::write(
            root.join("Cargo.toml"),
            "[package]\nname='x'\nversion='0.1.0'\n",
        )
        .unwrap();
        let mut state =
            DevTuiState::open(&root, glass_browser::cli::args::TuiLayout::Mobile).unwrap();
        state.selective_stash.pane = Pane::Hunks;
        state.selective_stash.path = "src/service.py".into();
        state.selective_stash.diff = long_diff();
        state.selective_stash.keep = true;
        state.selective_stash.hunks.insert(0);
        let render = |state: &DevTuiState| {
            let backend = TestBackend::new(42, 20);
            let mut terminal = Terminal::new(backend).unwrap();
            terminal
                .draw(|frame| render(frame, state, ratatui::layout::Rect::new(0, 0, 42, 20)))
                .unwrap();
            let buffer = terminal.backend().buffer().clone();
            (0..20)
                .map(|row| {
                    (0..42)
                        .map(|column| buffer[(column, row)].symbol())
                        .collect::<String>()
                })
                .collect::<Vec<_>>()
                .join("\n")
        };
        let initial = render(&state);
        assert!(initial.contains("chosen 1/1"), "{initial}");
        assert!(initial.contains("keep on"), "{initial}");
        assert!(initial.contains("FULL HUNK 1/1"), "{initial}");
        assert!(initial.contains("changed invoice line 1"), "{initial}");
        state.selective_stash.scroll = 25;
        let scrolled = render(&state);
        assert!(scrolled.contains("changed invoice line 30"), "{scrolled}");
        drop(state);
        std::fs::remove_dir_all(root).unwrap();
    }
}
