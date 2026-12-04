//! Configured editor servers start on the workspace actor when a document opens.
use std::sync::mpsc::{Receiver, TryRecvError};
#[derive(Default)]
pub(super) struct View {
    path: String,
    pending: Option<Receiver<Result<String, String>>>,
}
impl super::state::DevTuiState {
    pub(super) fn poll_language_route(&mut self, worker: &super::snapshot::SnapshotWorker) -> bool {
        let view = &mut self.language_route;
        if let Some(rx) = &view.pending {
            match rx.try_recv() {
                Ok(result) => {
                    view.pending = None;
                    if view.path == self.focused_editor_path {
                        self.status = match result {
                            Ok(name) if name.is_empty() => self.status.clone(),
                            Ok(name) => format!("Language service · {name}"),
                            Err(e) => e,
                        };
                    }
                    return true;
                }
                Err(TryRecvError::Empty) => return false,
                Err(_) => {
                    view.pending = None;
                    return true;
                }
            }
        }
        if !self.focused_editor_path.is_empty() && view.path != self.focused_editor_path {
            view.path = self.focused_editor_path.clone();
            match worker.language_route(view.path.clone()) {
                Ok(rx) => view.pending = Some(rx),
                Err(e) => self.status = e,
            }
            return true;
        }
        false
    }
}
