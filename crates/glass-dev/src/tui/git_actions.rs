use crate::git::actions::{ActionReview, CommitAction};
use std::sync::{Arc, mpsc::Receiver};

pub(super) enum Request {
    Prepare(CommitAction, String),
    Apply(Arc<ActionReview>, String),
}
pub(super) enum Response {
    Prepared(Arc<ActionReview>),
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
}
pub(super) fn execute(
    workspace: &crate::workspace::DevelopmentWorkspace,
    request: Request,
) -> Result<Response, String> {
    let git = workspace.git().ok_or("Git repository unavailable")?;
    match request {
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
            Ok(Response::Prepared(review)) => {
                view.message = review.message.clone();
                view.review = Some(review);
            }
            Ok(Response::Finished { recovery, message }) => {
                self.git_history.actions = None;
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
                if let Some(review) = &view.review {
                    let request = Request::Apply(review.clone(), view.message.clone());
                    state.queue_commit_action(worker, request);
                }
            }
            KeyCode::Esc | KeyCode::Char('n' | 'N') => view.confirming = false,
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
