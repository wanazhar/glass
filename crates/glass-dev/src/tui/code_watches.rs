//! Code debug settings are persisted and applied by the workspace actor.
use super::code_debug::Panel;
use crate::debug_options::{Conditions, Options};

pub(super) enum Request {
    Load,
    Watches(Vec<String>),
    Condition {
        path: String,
        line: u32,
        conditions: Conditions,
        session: Option<(String, u32)>,
    },
}
pub(super) struct Response {
    pub options: Options,
    pub message: Option<String>,
}
pub(super) fn execute(
    workspace: &mut crate::workspace::DevelopmentWorkspace,
    request: Request,
) -> Result<Response, String> {
    let mut message = None;
    let options = match request {
        Request::Load => workspace
            .project()
            .debug_options()
            .map_err(|e| e.to_string())?,
        Request::Watches(watches) => {
            message = Some("Watches saved for this workspace".into());
            workspace
                .project()
                .set_debug_watches(watches)
                .map_err(|e| e.to_string())?
        }
        Request::Condition {
            path,
            line,
            conditions,
            session,
        } => {
            if let Some((name, pid)) = &session {
                let debugger = workspace.debugger_mut(name).map_err(|e| e.to_string())?;
                if debugger.adapter_pid() != *pid {
                    return Err("Debug adapter changed. Open breakpoint conditions again.".into());
                }
                debugger
                    .validate_source_breakpoints(&[conditions.breakpoint(line)])
                    .map_err(|e| e.to_string())?;
            }
            let options = workspace
                .project()
                .set_breakpoint_conditions(&path, line, conditions)
                .map_err(|e| e.to_string())?;
            message = Some(format!(
                "Breakpoint conditions saved · {path}:{line} · applies on next launch"
            ));
            if let Some((name, _)) = session {
                let saved = workspace
                    .project()
                    .saved_breakpoints()
                    .map_err(|e| e.to_string())?;
                let breakpoints = saved
                    .get(&path)
                    .into_iter()
                    .flatten()
                    .map(|line| {
                        options
                            .breakpoints
                            .get(&path)
                            .and_then(|lines| lines.get(line))
                            .cloned()
                            .unwrap_or_default()
                            .breakpoint(*line)
                    })
                    .collect::<Vec<_>>();
                let absolute = workspace.project().root().join(&path);
                match workspace
                    .debugger_mut(&name)
                    .map_err(|e| e.to_string())?
                    .set_source_breakpoints(&absolute, &breakpoints)
                {
                    Ok(value) => {
                        let verified = value["breakpoints"].as_array().is_some_and(|rows| {
                            breakpoints.iter().zip(rows).any(|(requested, actual)| {
                                requested.line == u64::from(line)
                                    && actual["verified"].as_bool() == Some(true)
                            })
                        });
                        message = Some(if verified {
                            "Conditions saved and verified".into()
                        } else {
                            "Conditions saved · line unverified".into()
                        });
                    }
                    Err(error) => {
                        message = Some(format!(
                            "Conditions saved for next launch · live adapter update failed: {error}"
                        ))
                    }
                }
            }
            options
        }
    };
    Ok(Response { options, message })
}
impl super::state::DevTuiState {
    pub(super) fn queue_debug_settings(
        &mut self,
        worker: &super::snapshot::SnapshotWorker,
        request: Request,
    ) {
        match worker.debug_settings(request) {
            Ok(pending) => self.code_debug.settings_pending = Some(pending),
            Err(error) => self.code_debug.notice = Some(error),
        }
    }
    pub(super) fn poll_debug_settings(&mut self, worker: &super::snapshot::SnapshotWorker) -> bool {
        use std::sync::mpsc::TryRecvError;
        if self.code_debug.settings_load {
            self.code_debug.settings_load = false;
            self.queue_debug_settings(worker, Request::Load);
            return true;
        }
        let debug = &mut self.code_debug;
        let Some(pending) = &debug.settings_pending else {
            return false;
        };
        let result = match pending.try_recv() {
            Ok(result) => result,
            Err(TryRecvError::Empty) => return false,
            Err(TryRecvError::Disconnected) => Err("Debug settings worker stopped".into()),
        };
        debug.settings_pending = None;
        match result {
            Ok(response) => {
                debug.options = response.options;
                debug.frame_changed = true;
                debug.watch_selection = debug
                    .watch_selection
                    .min(debug.options.watches.len().saturating_sub(1));
                if debug.condition_loading {
                    let conditions = debug
                        .options
                        .breakpoints
                        .get(&debug.condition_path)
                        .and_then(|lines| lines.get(&debug.condition_line))
                        .cloned()
                        .unwrap_or_default();
                    debug.condition = conditions.condition.unwrap_or_default();
                    debug.condition_cursor = debug.condition.chars().count();
                    debug.hit_condition = conditions.hit_condition.unwrap_or_default();
                    debug.hit_cursor = debug.hit_condition.chars().count();
                    debug.condition_loading = false;
                }
                debug.notice = response.message;
            }
            Err(error) => {
                debug.condition_loading = false;
                debug.notice = Some(error);
            }
        }
        true
    }
}
pub(super) fn handle_key(
    state: &mut super::state::DevTuiState,
    worker: &super::snapshot::SnapshotWorker,
    key: crossterm::event::KeyEvent,
) -> bool {
    use crossterm::event::{KeyCode, KeyModifiers};
    let debug = &mut state.code_debug;
    let condition = debug.panel == Some(Panel::Breakpoint);
    let watching = debug.panel == Some(Panel::Watches);
    if !condition && !watching {
        return false;
    }
    if debug.settings_pending.is_some() || debug.settings_load {
        return true;
    }
    if condition || debug.watch_input.is_some() {
        if key.code == KeyCode::Tab && condition {
            debug.hit_field = !debug.hit_field;
            return true;
        }
        if condition {
            match key.code {
                KeyCode::Left => {
                    if debug.hit_field {
                        super::code_debug::cursor_left(&debug.hit_condition, &mut debug.hit_cursor);
                    } else {
                        super::code_debug::cursor_left(
                            &debug.condition,
                            &mut debug.condition_cursor,
                        );
                    }
                    return true;
                }
                KeyCode::Right => {
                    if debug.hit_field {
                        super::code_debug::cursor_right(
                            &debug.hit_condition,
                            &mut debug.hit_cursor,
                        );
                    } else {
                        super::code_debug::cursor_right(
                            &debug.condition,
                            &mut debug.condition_cursor,
                        );
                    }
                    return true;
                }
                KeyCode::Home => {
                    if debug.hit_field {
                        super::code_debug::cursor_home(&mut debug.hit_cursor);
                    } else {
                        super::code_debug::cursor_home(&mut debug.condition_cursor);
                    }
                    return true;
                }
                KeyCode::End => {
                    if debug.hit_field {
                        super::code_debug::cursor_end(&debug.hit_condition, &mut debug.hit_cursor);
                    } else {
                        super::code_debug::cursor_end(
                            &debug.condition,
                            &mut debug.condition_cursor,
                        );
                    }
                    return true;
                }
                _ => {}
            }
        }
        let input = if condition {
            if debug.hit_field {
                &mut debug.hit_condition
            } else {
                &mut debug.condition
            }
        } else {
            debug.watch_input.as_mut().unwrap()
        };
        match key.code {
            KeyCode::Esc => {
                if condition {
                    state.close_code_debug_panel();
                } else {
                    debug.watch_input = None;
                }
            }
            KeyCode::Backspace => {
                if condition {
                    if debug.hit_field {
                        super::code_debug::backspace(
                            &mut debug.hit_condition,
                            &mut debug.hit_cursor,
                        );
                    } else {
                        super::code_debug::backspace(
                            &mut debug.condition,
                            &mut debug.condition_cursor,
                        );
                    }
                } else {
                    input.pop();
                }
            }
            KeyCode::Char('u') if key.modifiers == KeyModifiers::CONTROL => {
                input.clear();
                if condition {
                    if debug.hit_field {
                        debug.hit_cursor = 0;
                    } else {
                        debug.condition_cursor = 0;
                    }
                }
            }
            KeyCode::Char(c)
                if !c.is_control()
                    && (key.modifiers.is_empty() || key.modifiers == KeyModifiers::SHIFT) =>
            {
                if condition {
                    if debug.hit_field {
                        super::code_debug::insert_char(
                            &mut debug.hit_condition,
                            &mut debug.hit_cursor,
                            c,
                            512,
                        );
                    } else {
                        super::code_debug::insert_char(
                            &mut debug.condition,
                            &mut debug.condition_cursor,
                            c,
                            512,
                        );
                    }
                } else if input.len() + c.len_utf8() <= 512 {
                    input.push(c);
                }
            }
            KeyCode::Enter => {
                let request = if condition {
                    let path = debug.condition_path.clone();
                    let line = debug.condition_line;
                    let conditions = Conditions {
                        condition: nonempty(&debug.condition),
                        hit_condition: nonempty(&debug.hit_condition),
                        log_message: debug
                            .options
                            .breakpoints
                            .get(&path)
                            .and_then(|rows| rows.get(&line))
                            .and_then(|c| c.log_message.clone()),
                    };
                    let session = state.active_debug_adapter();
                    Request::Condition {
                        path,
                        line,
                        conditions,
                        session,
                    }
                } else {
                    let input = debug.watch_input.take().unwrap();
                    let Some(input) = nonempty(&input) else {
                        return true;
                    };
                    let mut watches = debug.options.watches.clone();
                    if let Some(index) = debug.watch_edit.take() {
                        watches[index] = input;
                    } else if !watches.contains(&input) {
                        watches.push(input);
                    }
                    Request::Watches(watches)
                };
                state.queue_debug_settings(worker, request);
            }
            _ => {}
        }
        return true;
    }
    match key.code {
        KeyCode::Char('a') => {
            debug.watch_edit = None;
            debug.watch_input = Some(String::new());
        }
        KeyCode::Enter => {
            if let Some(expression) = debug.options.watches.get(debug.watch_selection) {
                debug.watch_input = Some(expression.clone());
                debug.watch_edit = Some(debug.watch_selection);
            }
        }
        KeyCode::Char('x') => {
            let mut watches = debug.options.watches.clone();
            if debug.watch_selection < watches.len() {
                watches.remove(debug.watch_selection);
                state.queue_debug_settings(worker, Request::Watches(watches));
            }
        }
        KeyCode::Char('u') => debug.watch_selection = debug.watch_selection.saturating_sub(1),
        KeyCode::Char('d') => {
            debug.watch_selection =
                (debug.watch_selection + 1).min(debug.options.watches.len().saturating_sub(1))
        }
        KeyCode::Char('v') => debug.panel = Some(Panel::Inspect),
        _ => return false,
    }
    true
}
fn nonempty(text: &str) -> Option<String> {
    let text = text.trim();
    (!text.is_empty()).then(|| text.to_owned())
}

pub(super) fn paste(state: &mut super::state::DevTuiState, text: &str) {
    let debug = &mut state.code_debug;
    if debug.settings_pending.is_some() || debug.settings_load {
        return;
    }
    let input = if debug.panel == Some(Panel::Breakpoint) {
        if debug.hit_field {
            Some(&mut debug.hit_condition)
        } else {
            Some(&mut debug.condition)
        }
    } else {
        debug.watch_input.as_mut()
    };
    if let Some(input) = input {
        if debug.panel == Some(Panel::Breakpoint) {
            if debug.hit_field {
                super::code_debug::insert_str(
                    &mut debug.hit_condition,
                    &mut debug.hit_cursor,
                    text,
                    512,
                );
            } else {
                super::code_debug::insert_str(
                    &mut debug.condition,
                    &mut debug.condition_cursor,
                    text,
                    512,
                );
            }
        } else {
            for c in text.chars().filter(|c| !c.is_control()) {
                if input.len() + c.len_utf8() <= 512 {
                    input.push(c);
                }
            }
        }
    }
}

#[cfg(test)]
mod cursor_tests {
    #[test]
    fn breakpoint_text_can_be_edited_at_both_ends() {
        let mut text = "invoice.total * tax_rate + shipping.total".to_string();
        let mut cursor = text.chars().count();
        super::super::code_debug::insert_char(&mut text, &mut cursor, '!', 512);
        assert!(text.ends_with('!'));
        super::super::code_debug::cursor_home(&mut cursor);
        super::super::code_debug::insert_char(&mut text, &mut cursor, '(', 512);
        assert!(text.starts_with('('));
        assert!(super::super::code_debug::caret_window(&text, cursor, 24).contains('▌'));
        super::super::code_debug::cursor_end(&text, &mut cursor);
        assert!(super::super::code_debug::caret_window(&text, cursor, 24).contains('▌'));
    }
}
