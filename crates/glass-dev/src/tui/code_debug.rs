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

fn char_byte(text: &str, cursor: usize) -> usize {
    text.char_indices()
        .nth(cursor)
        .map_or(text.len(), |(byte, _)| byte)
}
pub(super) fn cursor_left(text: &str, cursor: &mut usize) {
    *cursor = cursor.saturating_sub(1).min(text.chars().count());
}
pub(super) fn cursor_right(text: &str, cursor: &mut usize) {
    *cursor = (*cursor + 1).min(text.chars().count());
}
pub(super) fn cursor_end(text: &str, cursor: &mut usize) {
    *cursor = text.chars().count();
}
pub(super) fn cursor_home(cursor: &mut usize) {
    *cursor = 0;
}
pub(super) fn insert_char(text: &mut String, cursor: &mut usize, c: char, max: usize) {
    if text.len() + c.len_utf8() <= max {
        let byte = char_byte(text, *cursor);
        text.insert(byte, c);
        *cursor += 1;
    }
}
pub(super) fn insert_str(text: &mut String, cursor: &mut usize, value: &str, max: usize) {
    for c in value.chars().filter(|c| !c.is_control()) {
        insert_char(text, cursor, c, max);
    }
}
pub(super) fn backspace(text: &mut String, cursor: &mut usize) {
    if *cursor == 0 {
        return;
    }
    let byte = char_byte(text, *cursor - 1);
    text.remove(byte);
    *cursor -= 1;
}
pub(super) fn caret_window(text: &str, cursor: usize, width: usize) -> String {
    let width = width.max(4);
    let mut chars: Vec<char> = text.chars().collect();
    let cursor = cursor.min(chars.len());
    chars.insert(cursor, '▌');
    if chars.len() <= width {
        return chars.into_iter().collect();
    }
    let content = width.saturating_sub(2).max(1);
    let (start, end) = if cursor == 0 {
        (0, content.min(chars.len()))
    } else if cursor + 1 >= chars.len() {
        (chars.len().saturating_sub(content), chars.len())
    } else {
        let mut start = cursor.saturating_sub(content / 2);
        let mut end = (start + content).min(chars.len());
        start = end.saturating_sub(content);
        if end - start < content {
            end = (start + content).min(chars.len());
        }
        (start, end)
    };
    let mut out = String::new();
    if start > 0 {
        out.push('‹');
    }
    out.extend(chars[start..end].iter());
    if end < chars.len() {
        out.push('›');
    }
    out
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
    pub condition_cursor: usize,
    pub hit_condition: String,
    pub hit_cursor: usize,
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
