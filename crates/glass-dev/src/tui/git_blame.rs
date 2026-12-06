use std::sync::mpsc::{Receiver, TryRecvError};

use crate::git::blame::BlameSnapshot;

pub(super) struct BlameView {
    pub path: String,
    pub line: usize,
    pub selection: usize,
    pub from_history: bool,
    pub pending: Option<Receiver<Result<BlameSnapshot, String>>>,
    pub data: Option<BlameSnapshot>,
    pub error: Option<String>,
    pub open_source: bool,
    pub read_requested: bool,
}

impl BlameView {
    pub fn poll(&mut self) -> bool {
        let Some(pending) = &self.pending else {
            return false;
        };
        let result = match pending.try_recv() {
            Ok(result) => result,
            Err(TryRecvError::Empty) => return false,
            Err(TryRecvError::Disconnected) => Err("Git blame worker stopped".into()),
        };
        self.pending = None;
        match result {
            Ok(data) => {
                self.selection = self
                    .line
                    .saturating_sub(data.start)
                    .min(data.lines.len().saturating_sub(1));
                self.data = Some(data);
            }
            Err(error) => self.error = Some(error),
        }
        true
    }

    pub fn move_selection(&mut self, delta: isize) {
        if self.pending.is_some() {
            return;
        }
        if let Some(data) = &self.data {
            self.selection = self
                .selection
                .saturating_add_signed(delta)
                .min(data.lines.len().saturating_sub(1));
            self.line = data.start + self.selection;
        }
    }
}
