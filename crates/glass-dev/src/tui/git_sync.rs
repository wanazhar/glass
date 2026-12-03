use crate::git::sync::{Operation, Snapshot};
use std::sync::{Arc, mpsc::Receiver};

pub(super) enum Request {
    List,
    Apply(Arc<Snapshot>, usize, Operation),
}
pub(super) struct Response {
    pub snapshot: Arc<Snapshot>,
    pub message: Option<String>,
}
#[derive(Default)]
pub(super) struct View {
    pub snapshot: Option<Arc<Snapshot>>,
    pub selection: usize,
    pub pending: Option<Receiver<Result<Response, String>>>,
    pub confirmation: Option<Operation>,
    pub notice: Option<String>,
}
pub(super) fn execute(
    workspace: &crate::workspace::DevelopmentWorkspace,
    request: Request,
) -> Result<Response, String> {
    let git = workspace.git().ok_or("Git repository unavailable")?;
    let message = match request {
        Request::List => None,
        Request::Apply(snapshot, index, operation) => {
            if matches!(operation, Operation::Pull)
                && workspace.project().buffers().any(|buffer| buffer.dirty)
            {
                return Err("Save or discard unsaved Code buffers before pulling".into());
            }
            let target = snapshot
                .targets
                .get(index)
                .ok_or("Select a remote branch")?;
            git.sync_apply(&snapshot, target, operation)
                .map_err(|e| e.to_string())?;
            Some(format!(
                "{} completed · {}/{}",
                operation.label(),
                target.remote,
                target.branch
            ))
        }
    };
    Ok(Response {
        snapshot: Arc::new(git.sync_snapshot().map_err(|e| e.to_string())?),
        message,
    })
}
impl super::state::DevTuiState {
    pub(super) fn request_git_sync(
        &mut self,
        worker: &super::snapshot::SnapshotWorker,
        request: Request,
    ) {
        let view = self.git_history.sync.get_or_insert_with(Default::default);
        view.confirmation = None;
        view.notice = None;
        match worker.git_sync(request) {
            Ok(pending) => view.pending = Some(pending),
            Err(error) => view.notice = Some(error),
        }
    }
    pub(super) fn poll_git_sync(&mut self) -> bool {
        use std::sync::mpsc::TryRecvError;
        let Some(view) = &mut self.git_history.sync else {
            return false;
        };
        let Some(pending) = &view.pending else {
            return false;
        };
        let result = match pending.try_recv() {
            Ok(result) => result,
            Err(TryRecvError::Empty) => return false,
            Err(TryRecvError::Disconnected) => Err("Remote worker stopped".into()),
        };
        view.pending = None;
        match result {
            Ok(result) => {
                view.selection = view
                    .selection
                    .min(result.snapshot.targets.len().saturating_sub(1));
                view.snapshot = Some(result.snapshot);
                view.notice = result.message;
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
) {
    use crossterm::event::KeyCode;
    let view = state.git_history.sync.as_mut().unwrap();
    if view.pending.is_some() {
        return;
    }
    if let Some(operation) = view.confirmation {
        match code {
            KeyCode::Char('y' | 'Y') => {
                if let Some(snapshot) = view.snapshot.clone() {
                    let selection = view.selection;
                    state.request_git_sync(worker, Request::Apply(snapshot, selection, operation));
                }
            }
            KeyCode::Esc | KeyCode::Char('n' | 'N') => view.confirmation = None,
            _ => {}
        }
        return;
    }
    match code {
        KeyCode::Esc => state.git_history.sync = None,
        KeyCode::F(5) | KeyCode::Char('r') => state.request_git_sync(worker, Request::List),
        KeyCode::Up | KeyCode::Char('k') => view.selection = view.selection.saturating_sub(1),
        KeyCode::Down | KeyCode::Char('j') => {
            view.selection = view.selection.saturating_add(1).min(
                view.snapshot
                    .as_ref()
                    .map_or(0, |s| s.targets.len().saturating_sub(1)),
            )
        }
        KeyCode::Char('f') => view.confirmation = Some(Operation::Fetch),
        KeyCode::Char('l') => view.confirmation = Some(Operation::Pull),
        KeyCode::Char('p') => view.confirmation = Some(Operation::Push),
        KeyCode::Char('u') => view.confirmation = Some(Operation::Publish),
        KeyCode::Enter | KeyCode::Char('v') => {
            let Some(snapshot) = &view.snapshot else {
                return;
            };
            let Some(target) = snapshot.targets.get(view.selection) else {
                return;
            };
            let Some(tip) = &target.tip else {
                view.notice = Some("This branch has not been published to this remote".into());
                return;
            };
            let (pending, result) =
                match worker.submit_branch_comparison(snapshot.head.clone(), tip.clone()) {
                    Ok(pending) => (Some(pending), None),
                    Err(error) => (None, Some(Err(error))),
                };
            state.git_history.comparison = Some(super::git_history::BranchReview {
                base_label: format!("{} (outgoing)", snapshot.branch),
                target_label: format!("{}/{} (incoming)", target.remote, target.branch),
                target: tip.clone(),
                pane: Default::default(),
                selection: 0,
                pending,
                result,
                source: None,
                open_checkout: None,
            });
        }
        _ => {}
    }
}
