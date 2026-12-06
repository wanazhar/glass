//! Interactive REPL and editable locals retain stop, thread and frame identity.
use super::{code_debug::Stop, state::DevTuiState};
use crate::debugger::console::{Context, Local, Snapshot};
use crossterm::event::{KeyCode, KeyModifiers};
use serde_json::Value;
use std::{
    collections::VecDeque,
    sync::mpsc::{Receiver, TryRecvError},
};
pub(super) enum Request {
    Load(Stop, Option<i64>),
    Evaluate(Stop, Context, String),
    Children(Stop, Context, i64),
    Assign(Stop, Context, Local, String),
}
pub(super) enum Response {
    Loaded(Snapshot),
    Evaluated(Value),
    Children(Vec<Local>),
    Assigned(Value),
}
fn stopped<'a>(
    ws: &'a mut crate::workspace::DevelopmentWorkspace,
    stop: &Stop,
) -> Result<&'a mut crate::debugger::DebuggerSession, String> {
    let d = ws.debugger_mut(&stop.session).map_err(|e| e.to_string())?;
    d.profile_frame().map_err(|e| e.to_string())?;
    if d.adapter_pid() != stop.pid || d.profile_stop() != Some(stop.event) {
        return Err("Stopped debugger context changed; reload the console".into());
    }
    Ok(d)
}
pub(super) fn execute(
    ws: &mut crate::workspace::DevelopmentWorkspace,
    request: Request,
) -> Result<Response, String> {
    match request {
        Request::Load(stop, frame) => stopped(ws, &stop)?
            .console_snapshot(stop.event, frame)
            .map(Response::Loaded),
        Request::Evaluate(stop, ctx, text) => stopped(ws, &stop)?
            .console_evaluate(&ctx, &text)
            .map(Response::Evaluated),
        Request::Children(stop, ctx, reference) => stopped(ws, &stop)?
            .console_children(&ctx, reference)
            .map(Response::Children),
        Request::Assign(stop, ctx, local, value) => stopped(ws, &stop)?
            .console_assign(&ctx, &local, &value)
            .map(Response::Assigned),
    }
    .map_err(|e| e.to_string())
}
struct Edit {
    local: Local,
    context: Context,
    value: String,
    preview: bool,
}
#[derive(Default)]
pub(super) struct View {
    pub open: bool,
    requested: bool,
    frame: Option<i64>,
    stop: Option<Stop>,
    pending: Option<Receiver<Result<Response, String>>>,
    pending_stop: Option<Stop>,
    snapshot: Option<Snapshot>,
    selection: usize,
    locals_focus: bool,
    parents: Vec<(Vec<Local>, usize)>,
    input: String,
    input_cursor: usize,
    history: Vec<String>,
    history_index: Option<usize>,
    transcript: VecDeque<String>,
    transcript_bytes: usize,
    scroll: usize,
    edit: Option<Edit>,
    notice: String,
    result_reference: Option<i64>,
}
fn clean(value: &str, max: usize) -> String {
    value
        .chars()
        .filter(|c| !c.is_control() || *c == '\n' || *c == '\t')
        .take(max)
        .collect()
}
impl View {
    fn append(&mut self, text: String) {
        self.transcript_bytes += text.len();
        self.transcript.push_back(text);
        while self.transcript.len() > 128 || self.transcript_bytes > 65536 {
            if let Some(old) = self.transcript.pop_front() {
                self.transcript_bytes -= old.len();
            } else {
                break;
            }
        }
        self.scroll = 0;
    }
}
impl DevTuiState {
    pub(super) fn open_debug_console(&mut self) {
        let Some(stop) = self.code_debug_stop().cloned() else {
            self.status = "Debug console requires a stopped debug profile".into();
            return;
        };
        let frame = if self.code_debug.inspected.as_ref() == Some(&stop) {
            self.code_debug
                .frames
                .get(self.code_debug.selection)
                .map(|f| f.id)
        } else {
            None
        };
        self.close_code_debug_panel();
        let v = &mut self.debug_console;
        v.snapshot = None;
        v.open = true;
        v.requested = true;
        v.frame = frame;
        v.stop = Some(stop);
        v.edit = None;
        v.parents.clear();
        v.notice = "Loading stopped frame and locals…".into();
    }
    fn console_request(&mut self, worker: &super::snapshot::SnapshotWorker, request: Request) {
        let stop = match &request {
            Request::Load(s, _)
            | Request::Evaluate(s, ..)
            | Request::Children(s, ..)
            | Request::Assign(s, ..) => s.clone(),
        };
        match worker.debug_console(request) {
            Ok(rx) => {
                self.debug_console.pending = Some(rx);
                self.debug_console.pending_stop = Some(stop);
            }
            Err(e) => self.debug_console.notice = e,
        }
    }
    pub(super) fn poll_debug_console(&mut self, worker: &super::snapshot::SnapshotWorker) -> bool {
        if !self.debug_console.open {
            return false;
        }
        let current = self.code_debug_stop().cloned();
        let v = &mut self.debug_console;
        let mut changed = false;
        if v.stop != current {
            v.stop = current.clone();
            v.snapshot = None;
            v.edit = None;
            v.parents.clear();
            v.result_reference = None;
            v.frame = None;
            v.requested = current.is_some();
            v.notice = "Stopped frame changed; console context refreshed".into();
            changed = true;
        }
        if let Some(rx) = &v.pending {
            let result = match rx.try_recv() {
                Ok(r) => r,
                Err(TryRecvError::Empty) => return changed,
                Err(_) => Err("Debugger worker stopped".into()),
            };
            v.pending = None;
            if v.pending_stop != current {
                v.notice =
                    "Debugger changed during the request; inspect program state before retrying"
                        .into();
            } else {
                match result {
                    Ok(Response::Loaded(snapshot)) => {
                        v.frame = Some(snapshot.context.frame);
                        v.snapshot = Some(snapshot);
                        v.selection = 0;
                        v.parents.clear();
                        v.notice =
                            "Console ready · evaluations execute in the stopped program".into();
                    }
                    Ok(Response::Evaluated(value)) => {
                        v.result_reference =
                            value["variablesReference"].as_i64().filter(|r| *r > 0);
                        v.append(format!(
                            "= {}",
                            clean(
                                value["result"].as_str().unwrap_or("No value reported"),
                                8192
                            )
                        ));
                        v.requested = true;
                        v.notice = "Evaluation completed".into();
                    }
                    Ok(Response::Assigned(value)) => {
                        v.append(format!(
                            "Variable updated: {}",
                            clean(
                                value["value"]
                                    .as_str()
                                    .unwrap_or("adapter accepted the value"),
                                8192
                            )
                        ));
                        v.edit = None;
                        v.requested = true;
                        v.notice = "Variable updated; refreshing locals".into();
                    }
                    Ok(Response::Children(rows)) => {
                        if let Some(snapshot) = &mut v.snapshot {
                            v.parents
                                .push((std::mem::replace(&mut snapshot.locals, rows), v.selection));
                            v.selection = 0;
                        }
                        v.notice = "Inspecting children · Backspace returns to parent".into();
                    }
                    Err(e) => {
                        v.notice = e;
                        if let Some(edit) = &mut v.edit {
                            edit.preview = false;
                        }
                    }
                }
            }
            v.pending_stop = None;
            changed = true;
        }
        let v = &mut self.debug_console;
        if v.pending.is_none() && v.requested {
            v.requested = false;
            if let Some(stop) = current {
                let frame = v.frame;
                self.console_request(worker, Request::Load(stop, frame));
                return true;
            }
        }
        changed
    }
}
pub(super) fn key(
    state: &mut DevTuiState,
    worker: &super::snapshot::SnapshotWorker,
    code: KeyCode,
    modifiers: KeyModifiers,
) {
    let v = &mut state.debug_console;
    if v.pending.is_some() {
        return;
    }
    if let Some(edit) = &mut v.edit {
        if edit.preview {
            match code {
                KeyCode::Char('y') => {
                    let Some(stop) = v.stop.clone() else {
                        return;
                    };
                    let request = Request::Assign(
                        stop,
                        edit.context.clone(),
                        edit.local.clone(),
                        edit.value.clone(),
                    );
                    state.console_request(worker, request);
                }
                KeyCode::Esc => edit.preview = false,
                _ => {}
            }
        } else {
            match code {
                KeyCode::Esc => v.edit = None,
                KeyCode::Enter => edit.preview = true,
                KeyCode::Backspace => {
                    edit.value.pop();
                }
                KeyCode::Char('u') if modifiers.contains(KeyModifiers::CONTROL) => {
                    edit.value.clear()
                }
                KeyCode::Char(c) if !c.is_control() && edit.value.len() + c.len_utf8() <= 4096 => {
                    edit.value.push(c)
                }
                _ => {}
            }
        }
        return;
    }
    if code == KeyCode::Esc {
        v.open = false;
        return;
    }
    if code == KeyCode::Tab {
        v.locals_focus = !v.locals_focus;
        return;
    }
    if code == KeyCode::PageUp {
        v.scroll = v.scroll.saturating_add(10);
        return;
    }
    if code == KeyCode::PageDown {
        v.scroll = v.scroll.saturating_sub(10);
        return;
    }
    if v.locals_focus {
        let Some(snapshot) = &mut v.snapshot else {
            return;
        };
        let Some(stop) = v.stop.clone() else {
            return;
        };
        let mut request = None;
        match code {
            KeyCode::Up | KeyCode::Char('k') => v.selection = v.selection.saturating_sub(1),
            KeyCode::Down | KeyCode::Char('j') => {
                v.selection = (v.selection + 1).min(snapshot.locals.len().saturating_sub(1))
            }
            KeyCode::Backspace => {
                if let Some((rows, selection)) = v.parents.pop() {
                    snapshot.locals = rows;
                    v.selection = selection;
                }
            }
            KeyCode::Char('r') => v.requested = true,
            KeyCode::Char('[' | ']') => {
                let index = snapshot
                    .frames
                    .iter()
                    .position(|f| f.id == snapshot.context.frame)
                    .unwrap_or_default();
                let next = if code == KeyCode::Char('[') {
                    index.saturating_sub(1)
                } else {
                    (index + 1).min(snapshot.frames.len().saturating_sub(1))
                };
                v.frame = snapshot.frames.get(next).map(|f| f.id);
                v.requested = true;
                v.edit = None;
                v.result_reference = None;
            }
            KeyCode::Char('e') => {
                if !snapshot.can_set {
                    v.notice = "Adapter does not advertise variable editing".into();
                    return;
                }
                if let Some(local) = snapshot.locals.get(v.selection) {
                    if local.read_only {
                        v.notice = "Selected variable is read-only".into();
                        return;
                    }
                    v.edit = Some(Edit {
                        local: local.clone(),
                        context: snapshot.context.clone(),
                        value: local.value.clone(),
                        preview: false,
                    });
                }
            }
            KeyCode::Enter => {
                if v.parents.len() >= 16 {
                    v.notice = "Variable nesting limit reached".into();
                    return;
                }
                if let Some(reference) = snapshot.locals.get(v.selection).and_then(|l| l.reference)
                {
                    request = Some(Request::Children(stop, snapshot.context.clone(), reference));
                }
            }
            KeyCode::Char('o') => {
                if v.parents.len() >= 16 {
                    return;
                }
                if let Some(reference) = v.result_reference {
                    request = Some(Request::Children(stop, snapshot.context.clone(), reference));
                }
            }
            _ => {}
        }
        if let Some(request) = request {
            state.console_request(worker, request);
        }
    } else {
        match code {
            KeyCode::Char('u') if modifiers.contains(KeyModifiers::CONTROL) => {
                v.input.clear();
                v.input_cursor = 0;
                v.history_index = None;
            }
            KeyCode::Left => super::code_debug::cursor_left(&v.input, &mut v.input_cursor),
            KeyCode::Right => super::code_debug::cursor_right(&v.input, &mut v.input_cursor),
            KeyCode::Home => super::code_debug::cursor_home(&mut v.input_cursor),
            KeyCode::End => super::code_debug::cursor_end(&v.input, &mut v.input_cursor),
            KeyCode::Char(c) if !c.is_control() && v.input.len() + c.len_utf8() <= 4096 => {
                super::code_debug::insert_char(&mut v.input, &mut v.input_cursor, c, 4096);
                v.history_index = None;
            }
            KeyCode::Backspace => {
                super::code_debug::backspace(&mut v.input, &mut v.input_cursor);
                v.history_index = None;
            }
            KeyCode::Up => {
                let index = v
                    .history_index
                    .map_or(v.history.len().saturating_sub(1), |i| i.saturating_sub(1));
                if let Some(text) = v.history.get(index) {
                    v.input = text.clone();
                    super::code_debug::cursor_end(&v.input, &mut v.input_cursor);
                    v.history_index = Some(index);
                }
            }
            KeyCode::Down => {
                if let Some(index) = v.history_index {
                    if index + 1 < v.history.len() {
                        v.input = v.history[index + 1].clone();
                        super::code_debug::cursor_end(&v.input, &mut v.input_cursor);
                        v.history_index = Some(index + 1);
                    } else {
                        v.input.clear();
                        v.input_cursor = 0;
                        v.history_index = None;
                    }
                }
            }
            KeyCode::Enter => {
                let Some(stop) = v.stop.clone() else {
                    v.notice = "Wait for a stopped debug profile".into();
                    return;
                };
                let Some(context) = v.snapshot.as_ref().map(|s| s.context.clone()) else {
                    return;
                };
                if v.input.trim().is_empty() {
                    return;
                }
                let expression = std::mem::take(&mut v.input);
                v.input_cursor = 0;
                v.history.push(expression.clone());
                if v.history.len() > 64 {
                    v.history.remove(0);
                }
                v.history_index = None;
                v.append(format!("> {}", clean(&expression, 4096)));
                state.console_request(worker, Request::Evaluate(stop, context, expression));
            }
            _ => {}
        }
    }
}
pub(super) fn paste(state: &mut DevTuiState, text: &str) {
    let v = &mut state.debug_console;
    if v.pending.is_some() {
        return;
    }
    let target_is_input = v.edit.is_none() && !v.locals_focus;
    let mut input_cursor = v.input_cursor;
    let target = if let Some(edit) = &mut v.edit {
        if edit.preview {
            return;
        }
        &mut edit.value
    } else {
        if v.locals_focus {
            return;
        }
        &mut v.input
    };
    let cleaned = clean(text, 4096);
    if target.len() + cleaned.len() <= 4096 {
        if target_is_input {
            super::code_debug::insert_str(target, &mut input_cursor, &cleaned, 4096);
        } else {
            target.push_str(&cleaned);
        }
    }
    if target_is_input {
        v.input_cursor = input_cursor;
    }
}
pub(super) fn render(
    frame: &mut ratatui::Frame<'_>,
    state: &DevTuiState,
    area: ratatui::layout::Rect,
) {
    let v = &state.debug_console;
    let mut body = Vec::new();
    let mut focus = 0;
    if let Some(snapshot) = &v.snapshot {
        let label = snapshot
            .frames
            .iter()
            .find(|f| f.id == snapshot.context.frame)
            .map_or("frame", |f| f.name.as_str());
        body.push(format!(
            "{} · thread {} · frame {} ({})",
            v.stop.as_ref().map_or("session", |s| s.session.as_str()),
            snapshot.context.stop.thread_id,
            snapshot.context.frame,
            clean(label, 128)
        ));
    } else {
        body.push("No stopped frame loaded".into());
    }
    if let Some(edit) = &v.edit {
        body.push(format!(
            "{} {}",
            if edit.preview {
                "REVIEW VARIABLE CHANGE"
            } else {
                "Edit variable:"
            },
            clean(&edit.local.name, 256)
        ));
        body.push(format!("Current: {}", clean(&edit.local.value, 4096)));
        body.push(format!("New: {}", clean(&edit.value, 4096)));
        body.push(format!(
            "Pinned to frame {} · stop {}",
            edit.context.frame, edit.context.stop.sequence
        ));
    } else if v.locals_focus {
        body.push("[Locals] · Tab returns to console".into());
        let visible = usize::from(area.height.saturating_sub(10)).max(1);
        if let Some(snapshot) = &v.snapshot {
            let start = v.selection.saturating_sub(visible - 1);
            focus = body.len() + v.selection.saturating_sub(start);
            for (i, local) in snapshot.locals.iter().enumerate().skip(start).take(visible) {
                body.push(format!(
                    "{}{}{} = {} {}",
                    if i == v.selection { "› " } else { "  " },
                    if local.reference.is_some() {
                        "▸ "
                    } else {
                        ""
                    },
                    clean(&local.name, 256),
                    clean(&local.value, 2048),
                    clean(&local.kind, 128)
                ));
            }
            if snapshot.locals.is_empty() {
                body.push("No local variables reported".into());
            }
        }
    } else {
        body.push("[Console] · Tab inspects locals".into());
        let lines: Vec<_> = v
            .transcript
            .iter()
            .flat_map(|s| s.lines().map(str::to_owned))
            .collect();
        let visible = usize::from(area.height.saturating_sub(11)).max(1);
        let end = lines.len().saturating_sub(v.scroll);
        body.extend(
            lines
                .into_iter()
                .take(end)
                .skip(end.saturating_sub(visible)),
        );
        body.push(format!(
            "> {}",
            super::code_debug::caret_window(
                &clean(&v.input, 4096),
                v.input_cursor,
                usize::from(area.width.saturating_sub(4)).max(1)
            )
        ));
        focus = body.len() - 1;
    }
    let compact = area.width <= 48 || area.height <= 14;
    let help = if let Some(edit) = &v.edit {
        if edit.preview {
            "y apply · Esc edit"
        } else if compact {
            "Enter review · Esc cancel"
        } else {
            "Enter review · Ctrl-U clear · Esc cancel"
        }
    } else if v.locals_focus {
        if compact {
            "Enter expand · e edit · Ctrl-K all"
        } else {
            "j/k select · Enter children · e edit · o result children · [/] frame · r reload · Backspace parent · Esc"
        }
    } else if compact {
        "Enter eval · Tab locals · Ctrl-K all"
    } else {
        "Enter evaluate · Up/Down history · Ctrl-U clear · PgUp/PgDn output · Tab locals · Esc"
    };
    let footer = if compact {
        let mut rows = Vec::new();
        if v.pending.is_some() {
            rows.push("Debugger request…".to_string());
        } else if !v.notice.trim().is_empty() {
            rows.push(v.notice.clone());
        }
        rows.push(help.into());
        rows
    } else {
        let mut rows = vec![v.notice.clone(), help.into()];
        if v.pending.is_some() {
            rows.insert(0, "Debugger request in progress…".into());
        }
        rows
    };
    super::repository_manager::draw_focused(frame, area, " DEBUG CONSOLE ", body, footer, focus);
}

#[cfg(test)]
mod tests {
    use super::*;
    use glass_browser::cli::args::TuiLayout;
    use ratatui::{Terminal, backend::TestBackend, layout::Rect};
    use std::sync::atomic::{AtomicU64, Ordering};

    static NEXT_ROOT: AtomicU64 = AtomicU64::new(0);

    fn state() -> DevTuiState {
        let sequence = NEXT_ROOT.fetch_add(1, Ordering::Relaxed);
        let root = std::env::temp_dir().join(format!(
            "glass-debug-console-test-{}-{sequence}",
            std::process::id()
        ));
        std::fs::create_dir_all(&root).unwrap();
        std::fs::write(
            root.join("Cargo.toml"),
            "[package]\nname='x'\nversion='0.1.0'\n",
        )
        .unwrap();
        DevTuiState::open(&root, TuiLayout::Mobile).unwrap()
    }

    fn text(state: &DevTuiState, width: u16, height: u16) -> String {
        let mut terminal = Terminal::new(TestBackend::new(width, height)).unwrap();
        terminal
            .draw(|frame| render(frame, state, Rect::new(0, 0, width, height)))
            .unwrap();
        let buffer = terminal.backend().buffer();
        (0..height)
            .map(|y| {
                (0..width)
                    .map(|x| buffer[(x, y)].symbol())
                    .collect::<String>()
            })
            .collect::<Vec<_>>()
            .join("\n")
    }

    #[test]
    fn long_console_input_keeps_caret_visible_at_both_ends() {
        let mut state = state();
        state.debug_console.input = "alpha + beta + gamma + delta + epsilon + zeta".into();
        super::super::code_debug::cursor_end(
            &state.debug_console.input,
            &mut state.debug_console.input_cursor,
        );
        let end = text(&state, 42, 12);
        assert!(end.contains('▌'), "{end}");
        assert!(end.contains('›') || end.contains('‹'), "{end}");
        super::super::code_debug::cursor_home(&mut state.debug_console.input_cursor);
        let start = text(&state, 42, 12);
        assert!(start.contains('▌'), "{start}");
        assert_eq!(
            state.debug_console.input,
            "alpha + beta + gamma + delta + epsilon + zeta"
        );
    }

    #[test]
    fn short_console_preserves_expression_progress_and_primary_action() {
        let mut state = state();
        state.debug_console.input = "invoice.total * tax".into();
        state.debug_console.notice = "Stopped in invoice worker".into();
        let (_tx, rx) = std::sync::mpsc::channel();
        state.debug_console.pending = Some(rx);

        let short = text(&state, 42, 12);
        assert!(short.contains("invoice.total * tax"), "{short}");
        assert!(short.contains("Debugger request"), "{short}");
        assert!(short.contains("Enter eval"), "{short}");
        assert!(!short.contains("PgUp/PgDn output"), "{short}");

        let resized = text(&state, 42, 20);
        assert!(resized.contains("invoice.total * tax"), "{resized}");
        assert!(resized.contains("Enter eval"), "{resized}");
    }

    #[test]
    fn phone_locals_keep_the_selected_complete_value_visible() {
        let mut state = state();
        let value = "items=[invoice_subtotal_alpha, invoice_subtotal_beta, invoice_total_omega]";
        state.debug_console.locals_focus = true;
        state.debug_console.snapshot = Some(crate::debugger::console::Snapshot {
            context: crate::debugger::console::Context {
                pid: 7,
                stop: crate::debugger::ProfileStop {
                    sequence: 3,
                    thread_id: 11,
                },
                frame: 47,
            },
            frames: vec![crate::debugger::console::Frame {
                id: 47,
                name: "invoice_service".into(),
            }],
            locals: vec![crate::debugger::console::Local {
                name: "items".into(),
                value: value.into(),
                kind: "list".into(),
                reference: None,
                parent: 0,
                expression: None,
                read_only: true,
            }],
            can_set: false,
        });
        let output = text(&state, 42, 20);
        let compact: String = output.chars().filter(|c| !c.is_whitespace()).collect();
        let wanted: String = value.chars().filter(|c| !c.is_whitespace()).collect();
        assert!(compact.contains(&wanted), "{output}");
        assert!(output.contains("invoice_service"), "{output}");
    }
}
