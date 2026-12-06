//! Save pipelines run on the workspace actor and preserve queued editor input.
use crate::development::EditorBuffer;
use std::sync::mpsc::{Receiver, TryRecvError};
#[derive(Default)]
pub(super) struct View {
    requested: Option<EditorBuffer>,
    pending: Option<Receiver<Result<EditorBuffer, String>>>,
    path: String,
    close_after: bool,
}
impl View {
    pub fn inflight(&self) -> bool {
        self.requested.is_some() || self.pending.is_some()
    }
}
impl super::state::DevTuiState {
    pub(super) fn request_save_actions(&mut self, close_after: bool) -> bool {
        if self.save_actions.inflight() {
            self.status = "Save actions are already running".into();
            return true;
        }
        let enabled = self.workspace.try_lock().ok().is_some_and(|ws| {
            crate::editor_save::settings(&ws.project().config().editor, &self.focused_editor_path)
                .enabled()
        });
        if !enabled {
            return false;
        }
        if let Some(buffer) = self.focused_buffer() {
            self.save_actions.path = buffer.path.clone();
            self.save_actions.requested = Some(buffer);
            self.save_actions.close_after = close_after;
            self.editor_exit_prompt = None;
            self.status = "Saving with configured import/format actions…".into();
        }
        true
    }
    pub(super) fn poll_save_actions(&mut self, worker: &super::snapshot::SnapshotWorker) -> bool {
        if let Some(request) = self.save_actions.requested.take() {
            match worker.save_editor(request) {
                Ok(rx) => self.save_actions.pending = Some(rx),
                Err(e) => self.status = e,
            };
            return true;
        }
        let Some(rx) = &self.save_actions.pending else {
            return false;
        };
        let result = match rx.try_recv() {
            Ok(value) => value,
            Err(TryRecvError::Empty) => return false,
            Err(_) => Err("Save worker stopped".into()),
        };
        self.save_actions.pending = None;
        let close =
            self.save_actions.close_after && self.focused_editor_path == self.save_actions.path;
        self.save_actions.close_after = false;
        self.refresh_editor_projection();
        match result {
            Ok(buffer) => {
                self.code_assist.snippet = None;
                if close {
                    self.close_code_edit();
                }
                self.status = format!("Saved {} · configured save actions complete", buffer.path);
            }
            Err(error) => {
                self.status = format!("Save failed: {error}");
                if close {
                    self.editor_exit_prompt = Some(super::state::EditorExitPrompt::Unsaved);
                }
            }
        }
        true
    }
}
