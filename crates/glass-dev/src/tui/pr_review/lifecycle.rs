//! Native forms and immutable previews for PR lifecycle actions.
use super::*;
use crate::github::pr_lifecycle::{Action, Plan};
#[derive(Clone, Copy)]
enum Form {
    Create,
    Edit,
    Reviewers,
}
#[derive(Default)]
pub(super) struct View {
    pub open: bool,
    pub plan: Option<Plan>,
    form: Option<Form>,
    fields: [String; 5],
    field: usize,
    selection: usize,
    scroll: usize,
}
const ITEMS: [&str; 9] = [
    "Edit title / description / base",
    "Mark ready for review",
    "Convert to draft",
    "Request reviewers",
    "Close PR",
    "Reopen PR",
    "Merge commit",
    "Squash merge",
    "Rebase merge",
];
impl View {
    fn labels(&self) -> Vec<&str> {
        match self.form {
            Some(Form::Create) => vec![
                "Title",
                "Description (paste supports multiple lines)",
                "Head branch (publish first)",
                "Base branch (empty = repository default)",
                "Draft: true / false",
            ],
            Some(Form::Edit) => vec![
                "Title",
                "Description (paste supports multiple lines)",
                "Base branch",
            ],
            Some(Form::Reviewers) => vec![
                "Reviewer logins, comma separated",
                "Team slugs, comma separated",
            ],
            None => Vec::new(),
        }
    }
    fn action(&self) -> Option<Action> {
        Some(match self.form? {
            Form::Create => Action::Create {
                title: self.fields[0].clone(),
                body: self.fields[1].clone(),
                head: self.fields[2].clone(),
                base: self.fields[3].clone(),
                draft: match self.fields[4].trim() {
                    "true" => true,
                    "false" => false,
                    _ => return None,
                },
            },
            Form::Edit => Action::Edit {
                title: self.fields[0].clone(),
                body: self.fields[1].clone(),
                base: self.fields[2].clone(),
            },
            Form::Reviewers => {
                let names = |s: &str| {
                    s.split(',')
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                        .map(str::to_owned)
                        .collect()
                };
                Action::Reviewers {
                    users: names(&self.fields[0]),
                    teams: names(&self.fields[1]),
                }
            }
        })
    }
}
pub(super) fn key(
    state: &mut super::super::state::DevTuiState,
    worker: &super::super::snapshot::SnapshotWorker,
    code: KeyCode,
    modifiers: KeyModifiers,
) -> bool {
    let parent = &mut state.pr_review;
    if !parent.lifecycle.open {
        if parent.compose_visible
            || parent.pending.is_some()
            || parent.confirmation.is_some()
            || parent.deletion.is_some()
        {
            return false;
        }
        if code == KeyCode::Char('M') && parent.detail.is_some() {
            parent.lifecycle = View {
                open: true,
                ..Default::default()
            };
            return true;
        }
        if code == KeyCode::Char('n') && parent.detail.is_none() && !parent.repository.is_empty() {
            parent.lifecycle = View {
                open: true,
                form: Some(Form::Create),
                fields: [
                    String::new(),
                    String::new(),
                    state.git_branch.clone(),
                    String::new(),
                    "true".into(),
                ],
                ..Default::default()
            };
            return true;
        }
        return false;
    }
    if parent.pending.is_some() {
        return true;
    }
    let view = &mut parent.lifecycle;
    let mut action = None;
    let mut apply = None;
    if let Some(plan) = view.plan.clone() {
        match code {
            KeyCode::Char('y') => apply = Some(plan),
            KeyCode::Esc | KeyCode::Char('n') => view.plan = None,
            KeyCode::PageDown => view.scroll = view.scroll.saturating_add(6),
            KeyCode::PageUp => view.scroll = view.scroll.saturating_sub(6),
            _ => {}
        }
    } else if view.form.is_some() {
        match code {
            KeyCode::Esc => {
                view.form = None;
                if parent.detail.is_none() {
                    view.open = false;
                }
            }
            KeyCode::Tab => view.field = (view.field + 1) % view.labels().len(),
            KeyCode::BackTab => {
                view.field = (view.field + view.labels().len() - 1) % view.labels().len()
            }
            KeyCode::Char('u') if modifiers == KeyModifiers::CONTROL => {
                view.fields[view.field].clear()
            }
            KeyCode::Backspace => {
                view.fields[view.field].pop();
            }
            KeyCode::Char(c)
                if !c.is_control()
                    && (modifiers.is_empty() || modifiers == KeyModifiers::SHIFT) =>
            {
                if view.fields[view.field].len() + c.len_utf8() <= 65536 {
                    view.fields[view.field].push(c);
                }
            }
            KeyCode::Enter => {
                action = view.action();
                if action.is_none() {
                    parent.notice = Some("Draft must be true or false".into());
                }
            }
            _ => {}
        }
    } else {
        match code {
            KeyCode::Esc => view.open = false,
            KeyCode::Up | KeyCode::Char('k') => view.selection = view.selection.saturating_sub(1),
            KeyCode::Down | KeyCode::Char('j') => {
                view.selection = (view.selection + 1).min(ITEMS.len() - 1)
            }
            KeyCode::Enter => match view.selection {
                0 => {
                    if let Some(d) = &parent.detail {
                        view.form = Some(Form::Edit);
                        view.field = 0;
                        view.fields = [
                            d.pull.title.clone(),
                            d.body.clone(),
                            d.pull.base_ref_name.clone(),
                            String::new(),
                            String::new(),
                        ];
                    }
                }
                1 => action = Some(Action::Draft(false)),
                2 => action = Some(Action::Draft(true)),
                3 => {
                    view.form = Some(Form::Reviewers);
                    view.field = 0;
                    view.fields = Default::default();
                }
                4 => action = Some(Action::State(false)),
                5 => action = Some(Action::State(true)),
                6 => action = Some(Action::Merge("merge".into())),
                7 => action = Some(Action::Merge("squash".into())),
                8 => action = Some(Action::Merge("rebase".into())),
                _ => {}
            },
            _ => {}
        }
    }
    let request = if let Some(plan) = apply {
        Some(Request::LifecycleApply(plan))
    } else {
        action.map(|action| Request::LifecyclePrepare {
            repository: parent.repository.clone(),
            number: parent.detail.as_ref().map(|d| d.pull.number),
            expected: parent
                .detail
                .as_ref()
                .map(|d| (d.pull.head_ref_oid.clone(), d.pull.base_ref_oid.clone())),
            action,
        })
    };
    if let Some(request) = request {
        parent.notice = None;
        state.queue_pr_review(worker, request);
    }
    true
}
pub(super) fn paste(state: &mut super::super::state::DevTuiState, text: &str) -> bool {
    let parent = &mut state.pr_review;
    let view = &mut parent.lifecycle;
    if !view.open {
        return false;
    }
    if parent.pending.is_none() && view.form.is_some() && view.plan.is_none() {
        let multiline = view.field == 1;
        for c in text
            .chars()
            .filter(|c| !c.is_control() || *c == '\n' && multiline)
        {
            if view.fields[view.field].len() + c.len_utf8() <= 65536 {
                view.fields[view.field].push(c);
            }
        }
    }
    true
}
pub(super) fn render(
    frame: &mut ratatui::Frame<'_>,
    state: &super::super::state::DevTuiState,
    area: ratatui::layout::Rect,
) {
    let p = &state.pr_review;
    let v = &p.lifecycle;
    let mut body = vec![format!("Repository {}", p.repository)];
    let footer = if let Some(plan) = &v.plan {
        body.extend(
            plan.summary
                .iter()
                .flat_map(|s| s.lines().map(str::to_owned)),
        );
        vec!["Apply this PR action? y confirm · n/Esc cancel · PgUp/PgDn review".into()]
    } else if v.form.is_some() {
        for (i, label) in v.labels().iter().enumerate() {
            body.push(format!("{} {label}", if i == v.field { "›" } else { " " }));
            body.extend(v.fields[i].lines().take(3).map(str::to_owned));
            if v.fields[i].lines().count() > 3 {
                body.push("… full text appears in the preview".into());
            }
        }
        vec!["Tab/Shift-Tab field · Ctrl-U clear · Enter preview · Esc back".into()]
    } else {
        body.extend(
            ITEMS
                .iter()
                .enumerate()
                .map(|(i, s)| format!("{} {s}", if i == v.selection { "›" } else { " " })),
        );
        vec!["j/k select · Enter prepare · Esc return to review".into()]
    };
    let mut footer = footer;
    if let Some(e) = &p.notice {
        footer.insert(0, e.clone());
    }
    if p.pending.is_some() {
        footer.insert(0, "Loading PR action…".into());
    }
    super::super::repository_manager::draw(
        frame,
        area,
        " PULL REQUEST ACTIONS ",
        body,
        footer,
        v.scroll,
    );
}
