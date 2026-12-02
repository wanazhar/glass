use std::sync::mpsc::Receiver;

use super::state::{DebugFrameRow, DebugVariableRow};

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct Stop {
    pub session: String,
    pub pid: u32,
    pub event: crate::debugger::ProfileStop,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Panel {
    Actions,
    Inspect,
}

pub(super) struct Inspection {
    pub stack: serde_json::Value,
    pub locals: Result<serde_json::Value, String>,
}

#[derive(Default)]
pub(super) struct CodeDebug {
    pub leader: bool,
    pub panel: Option<Panel>,
    pub stops: Vec<Stop>,
    pub inspected: Option<Stop>,
    pub frame_changed: bool,
    pub request: Option<Receiver<Result<Inspection, String>>>,
    pub frames: Vec<DebugFrameRow>,
    pub locals: Vec<DebugVariableRow>,
    pub selection: usize,
    pub locals_offset: usize,
    pub notice: Option<String>,
    pub pending_confirmation: Option<Stop>,
}
