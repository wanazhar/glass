use crate::git::actions::{ActionReview, CommitAction};
use crate::git::rebase_plan::{RebaseAction, RebasePlan};
use std::sync::{Arc, mpsc::Receiver};

pub(super) enum Request {
    Prepare(CommitAction, String),
    Apply(Arc<ActionReview>, String),
    Plan(String),
    Rebase(RebasePlan),
}
pub(super) enum Response {
    Prepared(Arc<ActionReview>),
    Planned(RebasePlan),
    Finished { recovery: bool, message: String },
}
#[derive(Default)]
pub(super) struct ActionView {
    pub review: Option<Arc<ActionReview>>,
    pub message: String,
    pub editing: bool,
    pub confirming: bool,
    pub pending: Option<Receiver<Result<Response, String>>>,
    pub notice: Option<String>,
    pub scroll: u16,
    pub plan: Option<RebasePlan>,
    pub selection: usize,
}
pub(super) fn execute(
    workspace: &crate::workspace::DevelopmentWorkspace,
    request: Request,
) -> Result<Response, String> {
    let git = workspace.git().ok_or("Git repository unavailable")?;
    match request {
        Request::Plan(base) => git
            .prepare_rebase_plan(&base)
            .map(Response::Planned)
            .map_err(|error| error.to_string()),
        Request::Rebase(plan) => {
            if workspace.project().buffers().any(|buffer| buffer.dirty) {
                return Err("Save or discard unsaved Code buffers before rebasing".into());
            }
            let result = git.apply_rebase_plan(&plan);
            let recovery = git
                .recovery(None)
                .map_err(|error| error.to_string())?
                .operation
                .is_some();
            match result {
                Ok(()) => Ok(Response::Finished {
                    recovery,
                    message: format!("Rebase completed · undo ref {}", plan.backup),
                }),
                Err(error) if recovery => Ok(Response::Finished {
                    recovery,
                    message: format!("Rebase paused · undo ref {} · {error}", plan.backup),
                }),
                Err(error) => Err(error.to_string()),
            }
        }
        Request::Prepare(action, id) => git
            .prepare_commit_action(action, &id)
            .map(|review| Response::Prepared(Arc::new(review)))
            .map_err(|error| error.to_string()),
        Request::Apply(review, message) => {
            if workspace.project().buffers().any(|buffer| buffer.dirty) {
                return Err("Save or discard unsaved Code buffers before changing commits".into());
            }
            let result = git.apply_commit_action(&review, &message);
            let recovery = git
                .recovery(None)
                .map_err(|error| error.to_string())?
                .operation
                .is_some();
            match result {
                Ok(()) => Ok(Response::Finished {
                    recovery,
                    message: format!("{} completed", review.action.label()),
                }),
                Err(error) if recovery => Ok(Response::Finished {
                    recovery,
                    message: format!(
                        "{} paused · resolve conflicts or abort · {error}",
                        review.action.label()
                    ),
                }),
                Err(error) => Err(error.to_string()),
            }
        }
    }
}

impl super::state::DevTuiState {
    pub(super) fn request_rebase_plan(&mut self, worker: &super::snapshot::SnapshotWorker) {
        let history = &self.git_history;
        if history.branch_pane || history.pending.is_some() {
            return;
        }
        let Some(id) = history
            .data
            .as_ref()
            .and_then(|data| {
                history
                    .commit_indices()
                    .get(history.selection)
                    .and_then(|index| data.commits.get(*index))
            })
            .map(|commit| commit.id.clone())
        else {
            return;
        };
        self.queue_commit_action(worker, Request::Plan(id));
    }
    pub(super) fn request_commit_action(
        &mut self,
        worker: &super::snapshot::SnapshotWorker,
        action: CommitAction,
    ) {
        let history = &self.git_history;
        if history.branch_pane || history.pending.is_some() {
            return;
        }
        let Some(commit) = history.data.as_ref().and_then(|data| {
            history
                .commit_indices()
                .get(history.selection)
                .and_then(|index| data.commits.get(*index))
        }) else {
            return;
        };
        self.queue_commit_action(worker, Request::Prepare(action, commit.id.clone()));
    }
    pub(super) fn queue_commit_action(
        &mut self,
        worker: &super::snapshot::SnapshotWorker,
        request: Request,
    ) {
        let view = self
            .git_history
            .actions
            .get_or_insert_with(Default::default);
        view.notice = None;
        view.confirming = false;
        match worker.commit_action(request) {
            Ok(pending) => view.pending = Some(pending),
            Err(error) => view.notice = Some(error),
        }
    }
    pub(super) fn poll_commit_actions(&mut self, worker: &super::snapshot::SnapshotWorker) -> bool {
        use std::sync::mpsc::TryRecvError;
        let Some(view) = &mut self.git_history.actions else {
            return false;
        };
        let Some(pending) = &view.pending else {
            return false;
        };
        let result = match pending.try_recv() {
            Ok(result) => result,
            Err(TryRecvError::Empty) => return false,
            Err(TryRecvError::Disconnected) => Err("Git operation worker stopped".into()),
        };
        view.pending = None;
        match result {
            Ok(Response::Planned(plan)) => {
                view.plan = Some(plan);
            }
            Ok(Response::Prepared(review)) => {
                view.message = review.message.clone();
                view.review = Some(review);
            }
            Ok(Response::Finished { recovery, message }) => {
                self.git_history.actions = None;
                self.git_history.notice = Some(message.clone());
                self.status = message;
                if recovery {
                    self.close_git_history();
                    self.request_git_recovery(worker, None);
                } else {
                    self.refresh_git_history(worker);
                }
            }
            Err(error) => view.notice = Some(error),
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
    let view = state.git_history.actions.as_mut().unwrap();
    if view.pending.is_some() {
        return;
    }
    if view.confirming {
        match code {
            KeyCode::Char('y' | 'Y') | KeyCode::Enter => {
                if let Some(plan) = &view.plan {
                    let request = Request::Rebase(plan.clone());
                    state.queue_commit_action(worker, request);
                } else if let Some(review) = &view.review {
                    let request = Request::Apply(review.clone(), view.message.clone());
                    state.queue_commit_action(worker, request);
                }
            }
            KeyCode::Esc | KeyCode::Char('n' | 'N') => view.confirming = false,
            _ => {}
        }
        return;
    }
    if let Some(plan) = &mut view.plan {
        let selection = view.selection;
        match code {
            KeyCode::Esc if view.editing => view.editing = false,
            KeyCode::Esc => state.git_history.actions = None,
            KeyCode::Enter if view.editing => view.editing = false,
            KeyCode::Enter => view.confirming = true,
            KeyCode::Char('u') if view.editing && modifiers == KeyModifiers::CONTROL => {
                plan.entries[selection].message.clear()
            }
            KeyCode::Backspace if view.editing => {
                plan.entries[selection].message.pop();
            }
            KeyCode::Char(ch)
                if view.editing
                    && matches!(modifiers, KeyModifiers::NONE | KeyModifiers::SHIFT)
                    && plan.entries[selection].message.len() < 512 =>
            {
                plan.entries[selection].message.push(ch)
            }
            KeyCode::Up | KeyCode::Char('k') => view.selection = selection.saturating_sub(1),
            KeyCode::Down | KeyCode::Char('j') => {
                view.selection = (selection + 1).min(plan.entries.len() - 1)
            }
            KeyCode::Char('K') if selection > 0 => {
                plan.entries.swap(selection, selection - 1);
                view.selection -= 1;
            }
            KeyCode::Char('J') if selection + 1 < plan.entries.len() => {
                plan.entries.swap(selection, selection + 1);
                view.selection += 1;
            }
            KeyCode::Char(ch @ ('p' | 's' | 'f' | 'r' | 'd')) if modifiers.is_empty() => {
                plan.entries[selection].action = match ch {
                    's' => RebaseAction::Squash,
                    'f' => RebaseAction::Fixup,
                    'r' => RebaseAction::Reword,
                    'd' => RebaseAction::Drop,
                    _ => RebaseAction::Pick,
                };
                view.editing = ch == 'r';
            }
            _ => {}
        }
        return;
    }
    match code {
        KeyCode::Esc => state.git_history.actions = None,
        KeyCode::Tab
            if view
                .review
                .as_ref()
                .is_some_and(|review| review.action == CommitAction::Amend) =>
        {
            view.editing = !view.editing
        }
        KeyCode::Enter if view.editing => view.editing = false,
        KeyCode::Enter if view.review.is_some() => view.confirming = true,
        KeyCode::Char('u') if view.editing && modifiers == KeyModifiers::CONTROL => {
            view.message.clear()
        }
        KeyCode::Backspace if view.editing => {
            view.message.pop();
        }
        KeyCode::Char(ch)
            if view.editing
                && matches!(modifiers, KeyModifiers::NONE | KeyModifiers::SHIFT)
                && view.message.len() < 16 * 1024 =>
        {
            view.message.push(ch)
        }
        KeyCode::Up => view.scroll = view.scroll.saturating_sub(1),
        KeyCode::Down => view.scroll = view.scroll.saturating_add(1),
        KeyCode::PageUp => view.scroll = view.scroll.saturating_sub(10),
        KeyCode::PageDown => view.scroll = view.scroll.saturating_add(10),
        _ => {}
    }
}
