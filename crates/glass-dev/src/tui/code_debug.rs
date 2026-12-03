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
    Watches,
    Breakpoint,
}

pub(super) struct Inspection {
    pub stack: Option<serde_json::Value>,
    pub watches: Option<Vec<WatchValue>>,
    pub locals: Result<serde_json::Value, String>,
}

pub(super) enum Query {
    Stack(Option<i64>, Vec<String>),
    Children(i64),
}

pub(super) struct WatchValue {
    pub expression: String,
    pub value: Result<String, String>,
}

pub(super) struct VariableLevel {
    pub name: String,
    pub parent: Vec<DebugVariableRow>,
    pub selection: usize,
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
    pub variable_levels: Vec<VariableLevel>,
    pub opening_variable: Option<String>,
    pub notice: Option<String>,
    pub pending_confirmation: Option<Stop>,
    pub options: crate::debug_options::Options,
    pub settings_load: bool,
    pub settings_pending: Option<Receiver<Result<super::code_watches::Response, String>>>,
    pub condition_loading: bool,
    pub condition_path: String,
    pub condition_line: u32,
    pub condition: String,
    pub hit_condition: String,
    pub hit_field: bool,
    pub watch_values: Vec<WatchValue>,
    pub watch_selection: usize,
    pub watch_input: Option<String>,
    pub watch_edit: Option<usize>,
}

impl CodeDebug {
    pub fn reset_variables(&mut self) {
        self.locals.clear();
        self.locals_offset = 0;
        self.variable_levels.clear();
        self.opening_variable = None;
    }
}
