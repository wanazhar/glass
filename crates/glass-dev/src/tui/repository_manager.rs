//! Local repository management, with a pinned plan before each mutation.
use crate::git::repository_admin::{Action, Plan, Snapshot};
use crossterm::event::{KeyCode, KeyModifiers};
use std::sync::{
    Arc,
    mpsc::{Receiver, TryRecvError},
};
#[derive(Clone, Copy, Default)]
enum Pane {
    #[default]
    Branches,
    Tags,
    Remotes,
    Bisect,
}
impl Pane {
    fn next(self) -> Self {
        match self {
            Self::Branches => Self::Tags,
            Self::Tags => Self::Remotes,
            Self::Remotes => Self::Bisect,
            Self::Bisect => Self::Branches,
        }
    }
    fn label(self) -> &'static str {
        match self {
            Self::Branches => "Branches",
            Self::Tags => "Tags",
            Self::Remotes => "Remotes",
            Self::Bisect => "Bisect",
        }
    }
    fn index(self) -> usize {
        match self {
            Self::Branches => 0,
            Self::Tags => 1,
            Self::Remotes => 2,
            Self::Bisect => 3,
        }
    }
}
struct Form {
    kind: &'static str,
    values: Vec<(&'static str, String)>,
    field: usize,
}
impl Form {
    fn action(&self) -> Action {
        let v = |i: usize| self.values[i].1.clone();
        match self.kind {
            "branch" => Action::CreateBranch {
                name: v(0),
                target: v(1),
            },
            "rename" => Action::RenameBranch {
                from: v(0),
                to: v(1),
            },
            "tag" => Action::CreateTag {
                name: v(0),
                target: v(1),
            },
            "remote" => Action::AddRemote {
                name: v(0),
                url: v(1),
            },
            "url" => Action::SetRemote {
                name: v(0),
                url: v(1),
            },
            _ => Action::BisectStart {
                bad: v(0),
                good: v(1),
            },
        }
    }
}
pub(super) enum Request {
    List,
    Prepare(Action, String),
    Apply(Arc<Plan>),
    Inspect(&'static str, String),
}
pub(super) enum Response {
    Listed(Snapshot),
    Prepared(Arc<Plan>),
    Changed(String),
    Inspected(String),
}
#[derive(Default)]
pub(super) struct View {
    pub open: bool,
    pub requested: bool,
    pub pending: Option<Receiver<Result<Response, String>>>,
    snapshot: Option<Snapshot>,
    pane: Pane,
    selection: usize,
    selections: [usize; 4],
    form: Option<Form>,
    plan: Option<Arc<Plan>>,
    inspection: Option<String>,
    scroll: usize,
    notice: Option<String>,
}
pub(super) fn execute(
    ws: &crate::workspace::DevelopmentWorkspace,
    request: Request,
) -> Result<Response, String> {
    let git = ws.git().ok_or("Git repository unavailable")?;
    match request {
        Request::List => git
            .admin_snapshot()
            .map(Response::Listed)
            .map_err(|e| e.to_string()),
        Request::Prepare(action, stamp) => {
            if git.admin_snapshot().map_err(|e| e.to_string())?.stamp != stamp {
                return Err("Repository changed. Refresh before preparing an action.".into());
            }
            git.prepare_admin(action)
                .map(|p| Response::Prepared(Arc::new(p)))
                .map_err(|e| e.to_string())
        }
        Request::Apply(plan) => {
            if matches!(
                &plan.action,
                Action::BisectStart { .. } | Action::BisectMark(_) | Action::BisectReset
            ) && ws.project().buffers().any(|b| b.dirty)
            {
                return Err("Save or discard Code buffers before moving bisect HEAD".into());
            }
            git.apply_admin(&plan)
                .map(Response::Changed)
                .map_err(|e| e.to_string())
        }
        Request::Inspect(kind, name) => git
            .inspect_admin(kind, &name)
            .map(Response::Inspected)
            .map_err(|e| e.to_string()),
    }
}
impl super::state::DevTuiState {
    pub(super) fn open_repository_manager(&mut self) {
        self.repository_manager.open = true;
        self.repository_manager.requested = true;
        self.repository_manager.plan = None;
        self.repository_manager.form = None;
        self.repository_manager.inspection = None;
    }
    fn queue_repository_manager(
        &mut self,
        worker: &super::snapshot::SnapshotWorker,
        request: Request,
    ) {
        match worker.repository_manager(request) {
            Ok(rx) => self.repository_manager.pending = Some(rx),
            Err(e) => self.repository_manager.notice = Some(e),
        }
    }
    pub(super) fn poll_repository_manager(
        &mut self,
        worker: &super::snapshot::SnapshotWorker,
    ) -> bool {
        let view = &mut self.repository_manager;
        if view.requested && view.pending.is_none() {
            view.requested = false;
            self.queue_repository_manager(worker, Request::List);
            return true;
        }
        let Some(rx) = &view.pending else {
            return false;
        };
        let result = match rx.try_recv() {
            Ok(r) => r,
            Err(TryRecvError::Empty) => return false,
            Err(_) => Err("Repository worker stopped".into()),
        };
        view.pending = None;
        match result {
            Ok(Response::Listed(s)) => {
                view.snapshot = Some(s);
                view.selection = view.selection.min(view.rows().len().saturating_sub(1));
            }
            Ok(Response::Prepared(plan)) => {
                view.plan = Some(plan);
                view.notice = None;
            }
            Ok(Response::Inspected(text)) => {
                view.inspection = Some(text);
                view.scroll = 0;
            }
            Ok(Response::Changed(text)) => {
                view.plan = None;
                view.form = None;
                view.notice = Some(text);
                view.requested = true;
            }
            Err(e) => {
                view.notice = Some(e);
                view.plan = None;
            }
        }
        true
    }
}
impl View {
    fn cycle_pane(&mut self) {
        self.selections[self.pane.index()] = self.selection;
        self.pane = self.pane.next();
        self.selection =
            self.selections[self.pane.index()].min(self.rows().len().saturating_sub(1));
        self.selections[self.pane.index()] = self.selection;
    }

    fn rows(&self) -> Vec<String> {
        let Some(s) = &self.snapshot else {
            return Vec::new();
        };
        match self.pane {
            Pane::Branches => s
                .branches
                .iter()
                .enumerate()
                .map(|(index, branch)| {
                    let state = if branch.current {
                        "[current]"
                    } else if branch.worktree.is_some() {
                        "[other worktree]"
                    } else {
                        ""
                    };
                    let selected = if index == self.selection {
                        " [selected]"
                    } else {
                        ""
                    };
                    format!(
                        "{}  {} {state}{selected}",
                        branch.name,
                        &branch.id[..branch.id.len().min(12)]
                    )
                })
                .collect(),
            Pane::Tags => s
                .tags
                .iter()
                .map(|(name, id)| format!("{name}  {}", &id[..id.len().min(12)]))
                .collect(),
            Pane::Remotes => s.remotes.clone(),
            Pane::Bisect => s.bisect.lines().map(str::to_owned).collect(),
        }
    }
    fn selected(&self) -> Option<String> {
        let s = self.snapshot.as_ref()?;
        match self.pane {
            Pane::Branches => s
                .branches
                .get(self.selection)
                .map(|branch| branch.name.clone()),
            Pane::Tags => s.tags.get(self.selection).map(|r| r.0.clone()),
            Pane::Remotes => s.remotes.get(self.selection).cloned(),
            Pane::Bisect => None,
        }
    }
}
pub(super) fn handle_key(
    state: &mut super::state::DevTuiState,
    worker: &super::snapshot::SnapshotWorker,
    code: KeyCode,
    modifiers: KeyModifiers,
) {
    let view = &mut state.repository_manager;
    if view.pending.is_some() {
        return;
    }
    if let Some(plan) = view.plan.clone() {
        match code {
            KeyCode::Esc | KeyCode::Char('n') => view.plan = None,
            KeyCode::Char('y') => state.queue_repository_manager(worker, Request::Apply(plan)),
            _ => {}
        }
        return;
    }
    if view.inspection.is_some() {
        match code {
            KeyCode::Esc => view.inspection = None,
            KeyCode::Down | KeyCode::Char('j') | KeyCode::PageDown => {
                view.scroll = view.scroll.saturating_add(5)
            }
            KeyCode::Up | KeyCode::Char('k') | KeyCode::PageUp => {
                view.scroll = view.scroll.saturating_sub(5)
            }
            _ => {}
        }
        return;
    }
    if let Some(form) = &mut view.form {
        match code {
            KeyCode::Esc => view.form = None,
            KeyCode::Tab => form.field = (form.field + 1) % form.values.len(),
            KeyCode::BackTab => {
                form.field = (form.field + form.values.len() - 1) % form.values.len()
            }
            KeyCode::Char('u') if modifiers == KeyModifiers::CONTROL => {
                form.values[form.field].1.clear()
            }
            KeyCode::Backspace => {
                form.values[form.field].1.pop();
            }
            KeyCode::Enter => {
                if let Some(s) = &view.snapshot {
                    let request = Request::Prepare(form.action(), s.stamp.clone());
                    state.queue_repository_manager(worker, request);
                }
            }
            KeyCode::Char(c)
                if !c.is_control()
                    && (modifiers.is_empty() || modifiers == KeyModifiers::SHIFT) =>
            {
                let v = &mut form.values[form.field].1;
                if v.len() + c.len_utf8() <= 4096 {
                    v.push(c);
                }
            }
            _ => {}
        }
        return;
    }
    let mut action = None;
    match code {
        KeyCode::Esc => view.open = false,
        KeyCode::Tab => view.cycle_pane(),
        KeyCode::Up | KeyCode::Char('k') => view.selection = view.selection.saturating_sub(1),
        KeyCode::Down | KeyCode::Char('j') => {
            view.selection = (view.selection + 1).min(view.rows().len().saturating_sub(1))
        }
        KeyCode::Char('r') => {
            view.requested = true;
            view.notice = None;
        }
        KeyCode::Enter => {
            if let Some(name) = view.selected() {
                let kind = match view.pane {
                    Pane::Branches => "branch",
                    Pane::Tags => "tag",
                    _ => "remote",
                };
                state.queue_repository_manager(worker, Request::Inspect(kind, name));
            }
        }
        KeyCode::Char('n') => {
            let (kind, values) = match view.pane {
                Pane::Branches => (
                    "branch",
                    vec![("Name", String::new()), ("Target", "HEAD".into())],
                ),
                Pane::Tags => (
                    "tag",
                    vec![("Name", String::new()), ("Target", "HEAD".into())],
                ),
                Pane::Remotes => (
                    "remote",
                    vec![("Name", String::new()), ("URL", String::new())],
                ),
                Pane::Bisect => (
                    "bisect",
                    vec![
                        ("Bad commit", "HEAD".into()),
                        ("Good commit", String::new()),
                    ],
                ),
            };
            view.form = Some(Form {
                kind,
                values,
                field: 0,
            });
        }
        KeyCode::Char('e') => {
            if let Some(name) = view.selected() {
                let form = match view.pane {
                    Pane::Branches => Some(Form {
                        kind: "rename",
                        values: vec![("From", name), ("To", String::new())],
                        field: 1,
                    }),
                    Pane::Remotes => Some(Form {
                        kind: "url",
                        values: vec![("Remote", name), ("URL", String::new())],
                        field: 1,
                    }),
                    _ => None,
                };
                view.form = form;
            }
        }
        KeyCode::Char('d') => {
            if let Some(name) = view.selected() {
                action = match view.pane {
                    Pane::Branches => Some(Action::DeleteBranch(name)),
                    Pane::Tags => Some(Action::DeleteTag(name)),
                    Pane::Remotes => Some(Action::RemoveRemote(name)),
                    _ => None,
                };
            }
        }
        KeyCode::Char(c) if matches!(view.pane, Pane::Bisect) => {
            action = match c {
                'g' => Some(Action::BisectMark("good")),
                'b' => Some(Action::BisectMark("bad")),
                's' => Some(Action::BisectMark("skip")),
                'x' => Some(Action::BisectReset),
                _ => None,
            };
        }
        _ => {}
    }
    if let (Some(action), Some(s)) = (action, &state.repository_manager.snapshot) {
        let stamp = s.stamp.clone();
        state.queue_repository_manager(worker, Request::Prepare(action, stamp));
    }
}
pub(super) fn paste(state: &mut super::state::DevTuiState, text: &str) {
    let view = &mut state.repository_manager;
    if view.pending.is_some() || view.plan.is_some() {
        return;
    }
    if let Some(form) = &mut view.form {
        let value = &mut form.values[form.field].1;
        for c in text.chars().filter(|c| !c.is_control()) {
            if value.len() + c.len_utf8() <= 4096 {
                value.push(c);
            }
        }
    }
}
/// Short terminals show the active field rather than hiding it below other
/// values. The stored value stays intact; only its input preview is shortened.
pub(super) fn form_body(
    title: &str,
    fields: &[(&str, String)],
    selected: usize,
    area: ratatui::layout::Rect,
) -> (Vec<String>, usize) {
    let selected = selected.min(fields.len().saturating_sub(1));
    let short = area.height < 16;
    let mut body = vec![title.to_owned()];
    let label_width = fields
        .iter()
        .map(|(label, _)| label.len())
        .max()
        .unwrap_or(0)
        .min(usize::from(area.width.saturating_sub(8)) / 2);
    let label_text = |label: &str| {
        let text = glass_tui::text::clip(label, label_width);
        format!("{text:<label_width$}")
    };
    let mut focus = 0;
    for (i, (label, value)) in fields.iter().enumerate() {
        if short && i != selected {
            continue;
        }
        if i == selected {
            if short {
                body.push(format!("Field {}/{} · {label}", i + 1, fields.len()));
            }
            let budget = usize::from(area.width.min(84).saturating_sub(10))
                .saturating_sub(if short { 0 } else { label_width + 2 })
                .max(4);
            let line = ratatui::text::Line::raw(value.as_str());
            let mut used = 1;
            let mut tail = Vec::new();
            let graphemes: Vec<_> = line
                .styled_graphemes(ratatui::style::Style::default())
                .collect();
            for g in graphemes.iter().rev() {
                let width = ratatui::text::Span::raw(g.symbol).width();
                if used + width > budget {
                    break;
                }
                tail.push(g.symbol);
                used += width;
            }
            let hidden = tail.len() < graphemes.len();
            let preview = format!(
                "{}{}",
                if hidden { "…" } else { "" },
                tail.into_iter().rev().collect::<String>()
            );
            focus = body.len();
            body.push(if short {
                format!("› {preview}▌")
            } else {
                format!("› {}: {preview}▌", label_text(label))
            });
        } else {
            body.push(format!("  {}: {value}", label_text(label)));
        }
    }
    (body, focus)
}

/// Shared bounded terminal workbench layout. The action footer stays visible.
pub(super) fn draw(
    frame: &mut ratatui::Frame<'_>,
    area: ratatui::layout::Rect,
    title: &str,
    body: Vec<String>,
    footer: Vec<String>,
    scroll: usize,
) {
    draw_at(frame, area, title, body, footer, Position::Scroll(scroll));
}

/// Keep an entire wrapped item visible, including its selection marker.
pub(super) fn draw_focused(
    frame: &mut ratatui::Frame<'_>,
    area: ratatui::layout::Rect,
    title: &str,
    body: Vec<String>,
    footer: Vec<String>,
    focus: usize,
) {
    draw_at(frame, area, title, body, footer, Position::Focus(focus));
}

enum Position {
    Scroll(usize),
    Focus(usize),
}

fn draw_at(
    frame: &mut ratatui::Frame<'_>,
    area: ratatui::layout::Rect,
    title: &str,
    body: Vec<String>,
    footer: Vec<String>,
    position: Position,
) {
    use ratatui::{
        layout::Rect,
        style::Style,
        text::Line,
        widgets::{Clear, Paragraph, Wrap},
    };
    fn clean(s: String) -> Line<'static> {
        let mut chars = s.chars().filter(|c| !c.is_control());
        let mut text: String = chars.by_ref().take(65536).collect();
        if chars.next().is_some() {
            text.push_str(" … [line truncated]");
        }
        Line::from(text)
    }
    let area = if matches!(&position, Position::Focus(_)) && area.height >= 16 {
        let width = area.width.saturating_sub(4).clamp(1, 84);
        let measure = |rows: &[String]| {
            Paragraph::new(
                rows.iter()
                    .map(|row| Line::raw(row.clone()))
                    .collect::<Vec<_>>(),
            )
            .wrap(Wrap { trim: false })
            .line_count(width.saturating_sub(2).max(1))
        };
        let height = (measure(&body) + measure(&footer).min(5) + 3)
            .min(usize::from(area.height.saturating_sub(2)))
            .max(6) as u16;
        Rect::new(
            area.x + (area.width - width) / 2,
            area.y + (area.height - height) / 2,
            width,
            height,
        )
    } else {
        area
    };
    let block = glass_tui::theme::workspace::pane(title.to_owned());
    let inner = block.inner(area);
    let compact = area.width <= 48 || area.height <= 14;
    let footer_width = usize::from(inner.width.max(1));
    let footer: Vec<_> = footer
        .into_iter()
        .filter(|line| !line.trim().is_empty())
        .take(if compact { 2 } else { usize::MAX })
        .map(|line| {
            if compact {
                clean(glass_tui::text::clip(&line, footer_width))
            } else {
                clean(line)
            }
        })
        .collect();
    let height = Paragraph::new(footer.clone())
        .wrap(Wrap { trim: false })
        .line_count(inner.width)
        .clamp(1, if compact { 2 } else { 5 })
        .min(usize::from(inner.height.saturating_sub(3).max(1))) as u16;
    let content = Rect {
        height: inner.height.saturating_sub(height),
        ..inner
    };
    let foot = Rect {
        y: inner.y + content.height,
        height,
        ..inner
    };
    let mut body: Vec<_> = body.into_iter().take(4096).map(clean).collect();
    if let Some(first) = body.first_mut() {
        first.style = Style::default().fg(glass_tui::theme::workspace::colors().muted);
    }
    if let Position::Focus(focus) = &position {
        if let Some(selected) = body.get_mut(*focus) {
            selected.style = Style::default()
                .fg(glass_tui::theme::workspace::colors().text)
                .bg(glass_tui::theme::workspace::colors().selection);
        }
        for row in &mut body {
            if row.to_string().starts_with("Field ") {
                row.style =
                    Style::default().fg(glass_tui::theme::workspace::colors().accent_bright);
            }
        }
    }
    let scroll = match position {
        Position::Scroll(scroll) => scroll,
        Position::Focus(focus) => {
            let focus = focus.min(body.len().saturating_sub(1));
            let before = Paragraph::new(body[..focus].to_vec())
                .wrap(Wrap { trim: false })
                .line_count(content.width);
            let selected = body.get(focus).map_or(1, |line| {
                Paragraph::new(line.clone())
                    .wrap(Wrap { trim: false })
                    .line_count(content.width)
            });
            before
                .saturating_add(selected)
                .saturating_sub(usize::from(content.height))
                .min(before)
        }
    };
    frame.render_widget(Clear, area);
    frame.render_widget(block, area);
    frame.render_widget(
        Paragraph::new(body)
            .wrap(Wrap { trim: false })
            .scroll((scroll.min(u16::MAX as usize) as u16, 0)),
        content,
    );
    frame.render_widget(
        Paragraph::new(footer)
            .style(Style::default().fg(glass_tui::theme::workspace::colors().muted))
            .wrap(Wrap { trim: false }),
        foot,
    );
}
fn section_strip(active: Pane, width: u16) -> String {
    let labels = [Pane::Branches, Pane::Tags, Pane::Remotes, Pane::Bisect];
    let full = labels
        .into_iter()
        .map(|pane| {
            if pane.index() == active.index() {
                format!("[{}]", pane.label())
            } else {
                pane.label().into()
            }
        })
        .collect::<Vec<String>>()
        .join(" · ");
    if glass_tui::text::width(&full) <= usize::from(width) {
        full
    } else {
        format!("[{}] · Tab section", active.label())
    }
}

pub(super) fn render(
    frame: &mut ratatui::Frame<'_>,
    state: &super::state::DevTuiState,
    area: ratatui::layout::Rect,
) {
    let view = &state.repository_manager;
    let mut body = vec![section_strip(view.pane, area.width.saturating_sub(2))];
    let mut footer=vec!["Tab section · j/k select · Enter inspect · n new · e edit · d delete · r refresh · Esc close".into()];
    let mut scroll = 0;
    let mut focus = None;
    if let Some(plan) = &view.plan {
        body.extend(plan.description.lines().map(str::to_owned));
        footer = vec!["Apply this repository action? y confirm · n/Esc cancel".into()];
    } else if let Some(text) = &view.inspection {
        body = text.lines().map(str::to_owned).collect();
        scroll = view.scroll;
        footer = vec!["j/k or PgUp/PgDn scroll · Esc return".into()];
    } else if let Some(form) = &view.form {
        let (rows, field) = form_body(
            &format!("New/edit {}", form.kind),
            &form.values,
            form.field,
            area,
        );
        body = rows;
        focus = Some(field);
        footer = vec!["Tab/Shift-Tab field · Ctrl-U clear · Enter review · Esc cancel".into()];
    } else {
        let rows = view.rows();
        let available = usize::from(area.height).saturating_sub(10).max(1);
        let start = view.selection.saturating_sub(available - 1);
        if rows.is_empty() {
            body.push("No entries in this section".into());
        }
        for (i, row) in rows.into_iter().enumerate().skip(start).take(available) {
            body.push(format!(
                "{} {row}",
                if i == view.selection { "›" } else { " " }
            ));
        }
        if matches!(view.pane, Pane::Bisect) {
            footer=vec!["n start · g good · b bad · s skip · x finish/reset · Tab section · r refresh · Esc".into()];
        }
    }
    if view.pending.is_some() {
        footer = vec!["Working…".into()];
    }
    if let Some(notice) = &view.notice {
        footer.extend(notice.lines().take(2).map(str::to_owned));
    }
    if let Some(field) = focus {
        draw_focused(frame, area, " REPOSITORY MANAGEMENT ", body, footer, field);
    } else {
        draw(frame, area, " REPOSITORY MANAGEMENT ", body, footer, scroll);
    }
}

#[cfg(test)]
mod viewport_tests {
    use super::*;
    #[test]
    fn forms_keep_the_active_value_and_label_visible_above_a_phone_keyboard() {
        use ratatui::{Terminal, backend::TestBackend, layout::Rect};
        let fields = vec![
            ("Format", "ssh".into()),
            (
                "Signing key",
                "/home/example/.ssh/glass_workstation_signing_key_ed25519".into(),
            ),
            (
                "Allowed signers",
                "/home/example/.config/glass/git/organization_allowed_signers".into(),
            ),
            ("Sign commits", "false".into()),
            ("Sign tags", "false".into()),
        ];
        for (width, height) in [(42, 12), (42, 20), (58, 24), (80, 24), (110, 34)] {
            let mut terminal = Terminal::new(TestBackend::new(width, height)).unwrap();
            let area = Rect::new(0, 0, width, height);
            let (body, focus) = form_body("Repository signer settings", &fields, 4, area);
            terminal
                .draw(|frame| {
                    draw_focused(
                        frame,
                        area,
                        "Signing",
                        body.clone(),
                        vec!["Tab field · Enter review · Esc".into()],
                        focus,
                    )
                })
                .unwrap();
            let buffer = terminal.backend().buffer();
            let text = (0..height)
                .map(|y| {
                    (0..width)
                        .map(|x| buffer[(x, y)].symbol())
                        .collect::<String>()
                })
                .collect::<Vec<_>>()
                .join("\n");
            assert!(text.contains("Sign tags"), "{width}x{height}\n{text}");
            assert!(text.contains("false▌"), "{width}x{height}\n{text}");
            assert!(text.contains("Enter review"), "{width}x{height}\n{text}");
        }
    }
    #[test]
    fn short_workbench_footers_are_limited_to_two_rows() {
        use ratatui::{Terminal, backend::TestBackend, layout::Rect};
        let mut terminal = Terminal::new(TestBackend::new(42, 12)).unwrap();
        terminal
            .draw(|frame| {
                draw(
                    frame,
                    Rect::new(0, 0, 42, 12),
                    "Workbench",
                    vec!["ACTIVE BODY MARKER".into()],
                    vec![
                        "FOOTER_ONE transient collection progress with extra detail".into(),
                        "PRIMARY_HELP r run selection".into(),
                        "THIRD_SHOULD_NOT_FIT complete command catalogue".into(),
                    ],
                    0,
                )
            })
            .unwrap();
        let buffer = terminal.backend().buffer();
        let rows = (0..12)
            .map(|y| (0..42).map(|x| buffer[(x, y)].symbol()).collect::<String>())
            .collect::<Vec<_>>();
        let text = rows.join(
            "
",
        );
        assert!(text.contains("ACTIVE BODY MARKER"), "{text}");
        assert!(text.contains("FOOTER_ONE"), "{text}");
        assert!(text.contains("PRIMARY_HELP"), "{text}");
        assert!(!text.contains("THIRD_SHOULD_NOT_FIT"), "{text}");
        let first = rows
            .iter()
            .position(|row| row.contains("FOOTER_ONE"))
            .unwrap();
        let help = rows
            .iter()
            .position(|row| row.contains("PRIMARY_HELP"))
            .unwrap();
        assert!(
            help - first <= 1,
            "footer rows {first}/{help}
{text}"
        );
    }

    #[test]
    fn wrapped_lists_keep_the_selected_item_visible_on_short_terminals() {
        use ratatui::{Terminal, backend::TestBackend, layout::Rect};
        for (width, height) in [(42, 12), (42, 20), (58, 24), (80, 24)] {
            let mut terminal = Terminal::new(TestBackend::new(width, height)).unwrap();
            let rows: Vec<_> = (0..14).map(|i| format!("{} src/billing/日本語/customer_invoice_reconciliation_batch_{i:02}.py · 0/2 lines", if i == 7 { "›" } else { " " })).collect();
            terminal
                .draw(|frame| {
                    draw_focused(
                        frame,
                        Rect::new(0, 0, width, height),
                        "Coverage",
                        rows.clone(),
                        vec!["Enter open · Esc close".into()],
                        7,
                    )
                })
                .unwrap();
            let buffer = terminal.backend().buffer();
            let text = (0..height)
                .map(|y| {
                    (0..width)
                        .map(|x| buffer[(x, y)].symbol())
                        .collect::<String>()
                })
                .collect::<Vec<_>>()
                .join("\n");
            assert!(text.contains('›'), "{width}x{height}\n{text}");
            // The basename may wrap too; its distinguishing suffix must stay
            // visible together with the selected row marker.
            assert!(text.contains("_07.py"), "{width}x{height}\n{text}");
            assert!(text.contains("Enter open"));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ratatui::{Terminal, backend::TestBackend};

    fn rendered(state: &crate::tui::state::DevTuiState, width: u16, height: u16) -> String {
        let backend = TestBackend::new(width, height);
        let mut terminal = Terminal::new(backend).unwrap();
        terminal
            .draw(|frame| {
                render(
                    frame,
                    state,
                    ratatui::layout::Rect::new(0, 0, width, height),
                )
            })
            .unwrap();
        let buffer = terminal.backend().buffer().clone();
        (0..height)
            .map(|row| {
                (0..width)
                    .map(|column| buffer[(column, row)].symbol())
                    .collect::<String>()
            })
            .collect::<Vec<_>>()
            .join("\n")
    }

    fn fixture_state() -> (crate::tui::state::DevTuiState, std::path::PathBuf) {
        let root = std::env::temp_dir().join(format!(
            "glass-dev-repository-manager-{}",
            std::process::id()
        ));
        std::fs::create_dir_all(&root).unwrap();
        std::fs::write(
            root.join("Cargo.toml"),
            "[package]\nname='x'\nversion='0.1.0'\n",
        )
        .unwrap();
        let state = crate::tui::state::DevTuiState::open(
            &root,
            glass_browser::cli::args::TuiLayout::Mobile,
        )
        .unwrap();
        (state, root)
    }

    #[test]
    fn narrow_repository_navigation_keeps_active_section_visible() {
        let (mut state, root) = fixture_state();
        state.repository_manager.open = true;
        state.repository_manager.snapshot = Some(crate::git::repository_admin::Snapshot {
            branches: vec![crate::git::repository_admin::RepositoryBranch {
                name: "main".into(),
                id: "a".repeat(40),
                current: true,
                worktree: Some(root.display().to_string()),
            }],
            tags: vec![("v1".into(), "b".repeat(40))],
            remotes: vec!["origin https://example.invalid/repo.git".into()],
            bisect: "not running".into(),
            stamp: "stamp".into(),
        });
        for (pane, label) in [(Pane::Remotes, "[Remotes]"), (Pane::Bisect, "[Bisect]")] {
            state.repository_manager.pane = pane;
            for height in [20, 12] {
                let output = rendered(&state, 42, height);
                assert!(output.contains(label), "{label} at 42x{height}: {output}");
            }
        }
        drop(state);
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn repository_rows_keep_independent_selection_when_sections_cycle() {
        let mut view = View {
            snapshot: Some(crate::git::repository_admin::Snapshot {
                branches: vec![
                    crate::git::repository_admin::RepositoryBranch {
                        name: "alpha".into(),
                        id: "a".repeat(40),
                        current: false,
                        worktree: Some("/tmp/alpha-worktree".into()),
                    },
                    crate::git::repository_admin::RepositoryBranch {
                        name: "beta".into(),
                        id: "b".repeat(40),
                        current: true,
                        worktree: Some("/tmp/current-worktree".into()),
                    },
                ],
                tags: vec![("v1".into(), "c".repeat(40)), ("v2".into(), "d".repeat(40))],
                remotes: vec!["origin".into()],
                bisect: String::new(),
                stamp: "stamp".into(),
            }),
            ..Default::default()
        };
        view.selection = 1;
        view.cycle_pane();
        assert_eq!(view.pane.index(), Pane::Tags.index());
        view.selection = 1;
        view.cycle_pane();
        view.cycle_pane();
        view.cycle_pane();
        assert_eq!(view.pane.index(), Pane::Branches.index());
        assert_eq!(view.selection, 1);
    }

    #[test]
    fn repository_branch_rows_identify_current_selected_and_other_worktree() {
        let view = View {
            snapshot: Some(crate::git::repository_admin::Snapshot {
                branches: vec![
                    crate::git::repository_admin::RepositoryBranch {
                        name: "alpha".into(),
                        id: "a".repeat(40),
                        current: false,
                        worktree: Some("/tmp/alpha-worktree".into()),
                    },
                    crate::git::repository_admin::RepositoryBranch {
                        name: "beta".into(),
                        id: "b".repeat(40),
                        current: true,
                        worktree: Some("/tmp/current-worktree".into()),
                    },
                ],
                tags: Vec::new(),
                remotes: Vec::new(),
                bisect: String::new(),
                stamp: "stamp".into(),
            }),
            selection: 1,
            ..Default::default()
        };
        let rows = view.rows();
        assert!(rows[0].contains("[other worktree]"), "{rows:?}");
        assert!(!rows[0].contains("[selected]"), "{rows:?}");
        assert!(rows[1].contains("[current]"), "{rows:?}");
        assert!(rows[1].contains("[selected]"), "{rows:?}");
    }
}
