use std::sync::mpsc::{Receiver, TryRecvError};

use crate::git::GitRecovery;

#[derive(Default)]
pub(super) struct RecoveryView {
    pub open: bool,
    pub data: Option<GitRecovery>,
    pub pending: Option<Receiver<Result<GitRecovery, String>>>,
    pub error: Option<String>,
    pub stage: usize,
    pub scroll: u16,
    pub refresh: bool,
}

impl RecoveryView {
    pub fn poll(&mut self) -> bool {
        let Some(pending) = &self.pending else {
            return false;
        };
        let result = match pending.try_recv() {
            Ok(result) => result,
            Err(TryRecvError::Empty) => return false,
            Err(TryRecvError::Disconnected) => Err("Git recovery worker stopped".into()),
        };
        self.pending = None;
        match result {
            Ok(data) => self.data = Some(data),
            Err(error) => {
                self.data = None;
                self.error = Some(error);
            }
        }
        true
    }
}
