//! Reviewed Git maintenance workbench.
use crate::git::recovery_history::{Entry, ResetMode, Review};
use std::sync::{Arc, mpsc::Receiver};
pub(super) enum Request {
    List,
    Review(String),
    Reset(Arc<Review>, ResetMode),
    Recover(String, String),
}
pub(super) enum Response {
    Entries(Vec<Entry>),
    Reviewed(Arc<Review>),
    Changed(String),
}
#[derive(Default)]
pub(super) struct View {
    pub open: bool,
    pub requested: bool,
    pub pending: Option<Receiver<Result<Response, String>>>,
    pub entries: Vec<Entry>,
    pub selection: usize,
    pub review: Option<Arc<Review>>,
    pub mode: Option<ResetMode>,
    pub input: Option<String>,
    pub confirmation: Option<String>,
    pub notice: Option<String>,
    pub scroll: u16,
}
pub(super) fn execute(
    workspace: &crate::workspace::DevelopmentWorkspace,
    request: Request,
) -> Result<Response, String> {
    let git = workspace.git().ok_or("Git repository unavailable")?;
    match request {
        Request::List => git
            .reflog_entries()
            .map(Response::Entries)
            .map_err(|e| e.to_string()),
        Request::Review(target) => git
            .prepare_reset(&target)
            .map(|r| Response::Reviewed(Arc::new(r)))
            .map_err(|e| e.to_string()),
        Request::Reset(review, mode) => {
            if workspace.project().buffers().any(|b| b.dirty) {
                return Err("Save or discard unsaved Code buffers before resetting".into());
            }
            git.apply_reset(&review, mode).map_err(|e| e.to_string())?;
            Ok(Response::Changed(format!(
                "{} reset completed · undo ref {}",
                mode.label(),
                review.backup
            )))
        }
        Request::Recover(target, name) => {
            git.recover_reflog_branch(&target, &name)
                .map_err(|e| e.to_string())?;
            Ok(Response::Changed(format!(
                "Recovered {target} as local branch {name} · checkout unchanged"
            )))
        }
    }
}
impl super::state::DevTuiState {
    pub(super) fn open_git_tools(&mut self) {
        self.git_tools.open = true;
        self.git_tools.requested = true;
        self.git_tools.review = None;
        self.git_tools.input = None;
        self.git_tools.confirmation = None;
        self.git_tools.notice = None;
    }
    pub(super) fn queue_git_tools(
        &mut self,
        worker: &super::snapshot::SnapshotWorker,
        request: Request,
    ) {
        match worker.git_tools(request) {
            Ok(rx) => self.git_tools.pending = Some(rx),
            Err(e) => self.git_tools.notice = Some(e),
        }
    }
    pub(super) fn poll_git_tools(&mut self, worker: &super::snapshot::SnapshotWorker) -> bool {
        use std::sync::mpsc::TryRecvError;
        if self.git_tools.requested {
            self.git_tools.requested = false;
            self.queue_git_tools(worker, Request::List);
            return true;
        }
        let Some(rx) = &self.git_tools.pending else {
            return false;
        };
        let result = match rx.try_recv() {
            Ok(r) => r,
            Err(TryRecvError::Empty) => return false,
            Err(_) => Err("Git maintenance worker stopped".into()),
        };
        self.git_tools.pending = None;
        match result {
            Ok(Response::Entries(entries)) => {
                self.git_tools.entries = entries;
                self.git_tools.selection = self
                    .git_tools
                    .selection
                    .min(self.git_tools.entries.len().saturating_sub(1));
            }
            Ok(Response::Reviewed(review)) => {
                self.git_tools.review = Some(review);
                self.git_tools.mode = Some(ResetMode::Soft);
                self.git_tools.scroll = 0;
                self.git_tools.notice = None;
            }
            Ok(Response::Changed(message)) => {
                self.git_tools.notice = Some(message);
                self.git_tools.review = None;
                self.git_tools.input = None;
                self.git_tools.requested = true;
            }
            Err(e) => self.git_tools.notice = Some(e),
        }
        true
    }
}
pub(super) fn handle_key(
    state: &mut super::state::DevTuiState,
    worker: &super::snapshot::SnapshotWorker,
    code: crossterm::event::KeyCode,
    modifiers: crossterm::event::KeyModifiers,
) {
    use crossterm::event::{KeyCode, KeyModifiers};
    let view = &mut state.git_tools;
    if view.pending.is_some() {
        return;
    }
    if view.confirmation.is_some() {
        match code {
            KeyCode::Esc | KeyCode::Char('n' | 'N') => view.confirmation = None,
            KeyCode::Char('y' | 'Y') => {
                view.confirmation = None;
                let request = if let Some(review) = view.review.clone() {
                    Some(Request::Reset(review, view.mode.unwrap_or(ResetMode::Soft)))
                } else {
                    view.entries.get(view.selection).map(|e| {
                        Request::Recover(e.id.clone(), view.input.clone().unwrap_or_default())
                    })
                };
                if let Some(request) = request {
                    state.queue_git_tools(worker, request);
                }
            }
            _ => {}
        }
        return;
    }
    if let Some(input) = &mut view.input {
        match code {
            KeyCode::Esc => view.input = None,
            KeyCode::Char('u') if modifiers == KeyModifiers::CONTROL => input.clear(),
            KeyCode::Backspace => {
                input.pop();
            }
            KeyCode::Enter => {
                view.confirmation = Some(format!(
                    "Create recovery branch {input}? y confirm · n cancel"
                ))
            }
            KeyCode::Char(c)
                if !c.is_control()
                    && (modifiers.is_empty() || modifiers == KeyModifiers::SHIFT)
                    && input.len() + c.len_utf8() <= 240 =>
            {
                input.push(c);
            }
            _ => {}
        }
        return;
    }
    if view.review.is_some() {
        match code {
            KeyCode::Esc => view.review = None,
            KeyCode::Char('s') => view.mode = Some(ResetMode::Soft),
            KeyCode::Char('m') => view.mode = Some(ResetMode::Mixed),
            KeyCode::Char('h') => view.mode = Some(ResetMode::Hard),
            KeyCode::PageDown | KeyCode::Down => view.scroll = view.scroll.saturating_add(5),
            KeyCode::PageUp | KeyCode::Up => view.scroll = view.scroll.saturating_sub(5),
            KeyCode::Enter => {
                view.confirmation = Some(format!(
                    "Apply {} reset to the reviewed commit? y confirm · n cancel",
                    view.mode.unwrap_or(ResetMode::Soft).label()
                ))
            }
            _ => {}
        }
        return;
    }
    match code {
        KeyCode::Esc => view.open = false,
        KeyCode::Up | KeyCode::Char('k') => view.selection = view.selection.saturating_sub(1),
        KeyCode::Down | KeyCode::Char('j') => {
            view.selection = (view.selection + 1).min(view.entries.len().saturating_sub(1))
        }
        KeyCode::Char('r') => view.requested = true,
        KeyCode::Char('b') => {
            if let Some(entry) = view.entries.get(view.selection) {
                view.input = Some(format!("recovered-{}", &entry.id[..12]));
            }
        }
        KeyCode::Enter => {
            if let Some(entry) = view.entries.get(view.selection) {
                let id = entry.id.clone();
                state.queue_git_tools(worker, Request::Review(id));
            }
        }
        _ => {}
    }
}
pub(super) fn paste(state: &mut super::state::DevTuiState, text: &str) {
    let view = &mut state.git_tools;
    if view.pending.is_some() || view.confirmation.is_some() {
        return;
    }
    if let Some(input) = &mut view.input {
        for c in text.chars().filter(|c| !c.is_control()) {
            if input.len() + c.len_utf8() <= 240 {
                input.push(c);
            }
        }
    }
}
pub(super) fn render(
    frame: &mut ratatui::Frame<'_>,
    state: &super::state::DevTuiState,
    area: ratatui::layout::Rect,
) {
    use ratatui::{
        style::Style,
        text::Line,
        widgets::{Block, Borders, Clear, Paragraph, Wrap},
    };
    let view = &state.git_tools;
    let block = Block::default()
        .borders(Borders::ALL)
        .title(" REFLOG AND RECOVERY ");
    let inner = block.inner(area);
    let mut lines = Vec::new();
    if view.pending.is_some() {
        lines.push(Line::from("Working…"));
    }
    if let Some(input) = &view.input {
        lines.push(Line::from(
            "Recovery branch · Enter review · Ctrl-U clear · Esc back",
        ));
        lines.push(Line::from(format!("Name: {input}")));
    }
    if let Some(review) = &view.review {
        lines.push(Line::from(format!(
            "{} → {} · {}",
            &review.head[..12],
            &review.target[..12],
            review.branch
        )));
        lines.push(Line::from(format!("Undo ref: {}", review.backup)));
        lines.push(Line::from(
            "s soft: keep index/files · m mixed: keep files · h hard: restore target",
        ));
        lines.push(Line::from(format!(
            "Mode: {} · Enter review · PgUp/PgDn diff · Esc back",
            view.mode.unwrap_or(ResetMode::Soft).label()
        )));
        lines.push(Line::from(
            "Reset requires clean tracked files and saved Code buffers",
        ));
        let visible = usize::from(inner.height).saturating_sub(lines.len() + 2);
        lines.extend(
            review
                .patch
                .lines()
                .skip(view.scroll as usize)
                .take(visible)
                .map(|s| {
                    Line::from(
                        s.chars()
                            .map(|c| if c.is_control() { ' ' } else { c })
                            .take(4096)
                            .collect::<String>(),
                    )
                }),
        );
    } else if view.input.is_none() {
        lines.push(Line::from(
            "j/k select · Enter reset preview · b recover branch · r refresh · Esc close",
        ));
        let visible = usize::from(inner.height).saturating_sub(lines.len() + 2);
        let start = view.selection.saturating_sub(visible.saturating_sub(1));
        for (i, entry) in view.entries.iter().enumerate().skip(start).take(visible) {
            lines.push(
                Line::from(format!(
                    "{} {} {} {}",
                    if i == view.selection { "›" } else { " " },
                    entry.selector,
                    &entry.id[..12],
                    entry.message
                ))
                .style(if i == view.selection {
                    Style::default().fg(glass_tui::theme::workspace::colors().accent_bright)
                } else {
                    Style::default()
                }),
            );
        }
    }
    let mut footer = Vec::new();
    if let Some(question) = &view.confirmation {
        footer.push(
            Line::from(
                question
                    .chars()
                    .filter(|c| !c.is_control())
                    .collect::<String>(),
            )
            .style(Style::default().fg(glass_tui::theme::workspace::colors().warning)),
        );
    }
    if let Some(notice) = &view.notice {
        footer.extend(notice.lines().take(3).map(|line| {
            Line::from(
                line.chars()
                    .filter(|c| !c.is_control())
                    .take(512)
                    .collect::<String>(),
            )
        }));
    }
    let height = if footer.is_empty() {
        0
    } else {
        5.min(inner.height)
    };
    let body = ratatui::layout::Rect {
        height: inner.height.saturating_sub(height),
        ..inner
    };
    let foot = ratatui::layout::Rect {
        y: inner.y + body.height,
        height,
        ..inner
    };
    frame.render_widget(Clear, area);
    frame.render_widget(block, area);
    frame.render_widget(Paragraph::new(lines).wrap(Wrap { trim: false }), body);
    frame.render_widget(Paragraph::new(footer).wrap(Wrap { trim: false }), foot);
}
