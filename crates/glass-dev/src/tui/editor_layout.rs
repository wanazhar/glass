//! Two code panes share documents while retaining independent editor positions.
use super::{editor::EditorEngine, state::DevTuiState};
use crate::development::{Actor, EditorBuffer, TextSelection};
use serde::{Deserialize, Serialize};
use std::{
    path::PathBuf,
    time::{Duration, Instant},
};
#[derive(Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
pub(super) struct Position {
    pub path: String,
    pub line: u32,
    pub column: u32,
    pub scroll_line: usize,
    pub scroll_column: usize,
}
#[derive(Default, Serialize, Deserialize)]
struct Saved {
    version: u32,
    split: bool,
    active: usize,
    panes: [Position; 2],
    tabs: Vec<Position>,
}
#[derive(Default)]
struct Slot {
    position: Position,
    engine: Option<EditorEngine>,
    snippet: Option<super::code_assist::Snippet>,
    selection: Option<TextSelection>,
    hash: String,
}
#[derive(Default)]
pub(super) struct View {
    pub split: bool,
    pub active: usize,
    slots: [Slot; 2],
    pub inactive: Option<EditorBuffer>,
    writer: Option<super::state_file::Writer>,
    file: Option<PathBuf>,
    document: Vec<u8>,
    last_tick: Option<Instant>,
    pending_focus: Option<(String, usize)>,
}
pub(super) fn areas(view: &View, area: ratatui::layout::Rect) -> [ratatui::layout::Rect; 2] {
    use ratatui::layout::{Constraint, Direction, Layout};
    if !view.split || area.width < 60 || area.height < 22 {
        return [area, ratatui::layout::Rect::default()];
    }
    let direction = if area.width >= 110 {
        Direction::Horizontal
    } else {
        Direction::Vertical
    };
    let panes = Layout::default()
        .direction(direction)
        .constraints([Constraint::Percentage(50), Constraint::Percentage(50)])
        .split(area);
    [panes[0], panes[1]]
}
pub(super) fn active_area(
    state: &DevTuiState,
    area: ratatui::layout::Rect,
) -> ratatui::layout::Rect {
    let panes = areas(&state.editor_layout, area);
    if panes[1].is_empty() {
        area
    } else {
        panes[state.editor_layout.active]
    }
}
impl View {
    fn current(state: &DevTuiState) -> Position {
        Position {
            path: state.focused_editor_path.clone(),
            line: state.focused_editor_line,
            column: state.focused_editor_column,
            scroll_line: if !state.code_edit_mode && state.surface == super::state::DevSurface::Code
            {
                state.current_scroll() as usize
            } else {
                state.editor_scroll_line
            },
            scroll_column: state.editor_scroll_column,
        }
    }
    pub(super) fn refresh(&mut self, buffers: &[EditorBuffer]) {
        let path = &self.slots[1 - self.active].position.path;
        self.inactive = buffers.iter().find(|b| &b.path == path).cloned();
    }
}
impl DevTuiState {
    fn layout_file(&self) -> Result<PathBuf, String> {
        Ok(self
            .ws()?
            .project()
            .timeline()
            .path()
            .with_file_name("editor-layout.json"))
    }
    fn activate_editor_position(
        &mut self,
        position: &Position,
        selection: Option<TextSelection>,
    ) -> Result<(), String> {
        if position.path.is_empty() {
            return Ok(());
        }
        let (index, line, column) = {
            let mut ws = self.ws_mut()?;
            let p = ws.project_mut();
            let b = p
                .open_buffer(&position.path, Actor::local())
                .map_err(|e| e.to_string())?;
            let line = position
                .line
                .max(1)
                .min(b.content.split('\n').count().max(1) as u32);
            let column = position.column.max(1).min(
                b.content
                    .split('\n')
                    .nth(line as usize - 1)
                    .unwrap_or_default()
                    .chars()
                    .count() as u32
                    + 1,
            );
            p.set_buffer_cursor(&b.path, line, column)
                .map_err(|e| e.to_string())?;
            if p.set_buffer_selection(&b.path, selection, Actor::local())
                .is_err()
            {
                p.set_buffer_selection(&b.path, None, Actor::local())
                    .map_err(|e| e.to_string())?;
            }
            (
                p.buffers()
                    .position(|v| v.path == b.path)
                    .unwrap_or_default(),
                line,
                column,
            )
        };
        self.editor_buffer_index = index;
        self.surface_scroll.insert(
            super::state::DevSurface::Code,
            position.scroll_line.min(u16::MAX as usize),
        );
        self.editor_scroll_line = position.scroll_line.min(1_000_000);
        self.editor_scroll_column = position.scroll_column.min(1_000_000);
        self.focused_editor_line = line;
        self.focused_editor_column = column;
        self.refresh_editor_projection();
        Ok(())
    }
    pub(super) fn editor_layout_action(&mut self, action: &str) -> Result<String, String> {
        self.editor_layout.pending_focus = None;
        match self.try_editor_layout_action(action) {
            Err(error) if action == "other" && error.contains("workspace busy") => {
                self.editor_layout.pending_focus =
                    Some((self.focused_editor_path.clone(), self.editor_layout.active));
                Ok("Editor pane focus queued until the workspace is free".into())
            }
            result => result,
        }
    }
    fn try_editor_layout_action(&mut self, action: &str) -> Result<String, String> {
        if action == "restore-layout" {
            self.restore_editor_layout();
            return Ok("Editor layout restored".into());
        }
        if self.focused_editor_path.is_empty() {
            return Err("Open a code file first".into());
        }
        match action {
            "split" => {
                if !self.editor_layout.split {
                    let position = View::current(self);
                    self.editor_layout.slots[self.editor_layout.active].position = position.clone();
                    self.editor_layout.slots[1 - self.editor_layout.active].position = position;
                    self.editor_layout.split = true;
                }
            }
            "other" => {
                if !self.editor_layout.split {
                    return Err("Split the editor first".into());
                }
                let current = View::current(self);
                let current_hash = crate::git::diff_fingerprint(&self.focused_editor_content);
                let active = self.editor_layout.active;
                let position = self.editor_layout.slots[1 - active].position.clone();
                // Resolve the target before changing focus, preserving the current pane on error.
                let hash = {
                    let mut ws = self.ws_mut()?;
                    let b = ws
                        .project_mut()
                        .open_buffer(&position.path, Actor::local())
                        .map_err(|e| e.to_string())?;
                    crate::git::diff_fingerprint(&b.content)
                };
                let slot = &mut self.editor_layout.slots[active];
                slot.position = current;
                slot.engine = Some(std::mem::take(&mut self.editor_engine));
                slot.snippet = self.code_assist.snippet.take();
                slot.selection = self.focused_editor_selection.clone();
                slot.hash = current_hash;
                self.editor_layout.active = 1 - active;
                let selection = if hash == self.editor_layout.slots[1 - active].hash {
                    self.editor_layout.slots[1 - active].selection.clone()
                } else {
                    None
                };
                if let Err(error) = self.activate_editor_position(&position, selection) {
                    self.editor_layout.active = active;
                    self.editor_engine = self.editor_layout.slots[active]
                        .engine
                        .take()
                        .unwrap_or_default();
                    self.code_assist.snippet = self.editor_layout.slots[active].snippet.take();
                    return Err(error);
                }
                let slot = &mut self.editor_layout.slots[1 - active];
                if slot.hash == crate::git::diff_fingerprint(&self.focused_editor_content) {
                    self.editor_engine = slot.engine.take().unwrap_or_default();
                    self.code_assist.snippet = slot.snippet.take();
                } else {
                    self.editor_engine.enter_normal();
                    self.code_assist.snippet = None;
                }
            }
            "unsplit" => {
                let position = View::current(self);
                self.editor_layout.split = false;
                self.editor_layout.active = 0;
                self.editor_layout.slots[0].position = position;
                self.editor_layout.slots[1] = Slot::default();
                self.editor_layout.inactive = None;
            }
            _ => return Err("Unknown editor layout action".into()),
        }
        self.refresh_editor_projection();
        self.editor_layout.last_tick = None;
        self.tick_editor_layout();
        Ok(format!(
            "Editor pane {}{} · editor other switches focus",
            self.editor_layout.active + 1,
            if self.editor_layout.split {
                " of 2"
            } else {
                ""
            }
        ))
    }
    pub(super) fn restore_editor_layout(&mut self) {
        let result = || -> Result<Option<Saved>, String> {
            let path = self.layout_file()?;
            super::state_file::read(&path, 128 * 1024)
        };
        let saved = match result() {
            Ok(Some(saved)) if saved.version == 1 && saved.active < 2 && saved.tabs.len() <= 32 => {
                saved
            }
            Ok(None) => return,
            Ok(_) => {
                self.status = "Editor layout has an unsupported format".into();
                return;
            }
            Err(e) => {
                self.status = format!("Editor layout could not be restored: {e}");
                return;
            }
        };
        let mut bytes = 0;
        let mut admitted = std::collections::BTreeSet::new();
        let mut positions = saved.tabs.clone();
        positions.extend(saved.panes.iter().cloned());
        for position in &positions {
            if position.path.is_empty() || admitted.contains(&position.path) || admitted.len() >= 32
            {
                continue;
            }
            let size = self
                .ws()
                .ok()
                .and_then(|ws| {
                    ws.project()
                        .normalize_existing_file_path(&position.path)
                        .ok()
                        .and_then(|p| std::fs::metadata(ws.project().root().join(p)).ok())
                })
                .map_or(usize::MAX, |m| m.len() as usize);
            if size > (16 * 1024 * 1024usize).saturating_sub(bytes) {
                continue;
            }
            if self.activate_editor_position(position, None).is_ok() {
                bytes = bytes.saturating_add(size);
                admitted.insert(position.path.clone());
            }
        }
        self.editor_layout.split =
            saved.split && saved.panes.iter().all(|p| admitted.contains(&p.path));
        self.editor_layout.active = if admitted.contains(&saved.panes[saved.active].path) {
            saved.active
        } else {
            1 - saved.active
        };
        for (i, position) in saved.panes.iter().enumerate() {
            if admitted.contains(&position.path) {
                self.editor_layout.slots[i].position = position.clone();
            }
        }
        let target = saved.panes[self.editor_layout.active].clone();
        if admitted.contains(&target.path)
            && let Err(e) = self.activate_editor_position(&target, None)
        {
            self.status = format!("Editor layout could not restore focus: {e}");
        }
        self.editor_layout.last_tick = None;
    }
    pub(super) fn flush_editor_layout(&mut self) {
        self.editor_layout.last_tick = None;
        self.tick_editor_layout();
    }
    pub(super) fn tick_editor_layout(&mut self) -> bool {
        if let Some((path, active)) = self.editor_layout.pending_focus.take() {
            if path != self.focused_editor_path || active != self.editor_layout.active {
                self.status = "Editor pane focus canceled because the source changed".into();
                return true;
            }
            match self.try_editor_layout_action("other") {
                Err(error) if error.contains("workspace busy") => {
                    self.editor_layout.pending_focus = Some((path, active));
                    return false;
                }
                Ok(message) => self.status = message,
                Err(error) => self.status = format!("Editor pane focus failed: {error}"),
            }
            return true;
        }
        if self
            .editor_layout
            .last_tick
            .is_some_and(|t| t.elapsed() < Duration::from_millis(500))
        {
            return false;
        }
        self.editor_layout.last_tick = Some(Instant::now());
        if let Some(error) = self.editor_layout.writer.as_ref().and_then(|w| w.error()) {
            self.status = format!("Editor layout save failed: {error}");
        }
        if self.focused_editor_path.is_empty() {
            return false;
        }
        let position = View::current(self);
        let active = self.editor_layout.active;
        self.editor_layout.slots[active].position = position;
        let tabs = match self.workspace.try_lock() {
            Ok(ws) => ws
                .project()
                .buffers()
                .take(32)
                .map(|b| Position {
                    path: b.path.clone(),
                    line: b.cursor_line,
                    column: b.cursor_column,
                    ..Position::default()
                })
                .collect(),
            Err(_) => return false,
        };
        let saved = Saved {
            version: 1,
            split: self.editor_layout.split,
            active,
            panes: std::array::from_fn(|i| self.editor_layout.slots[i].position.clone()),
            tabs,
        };
        let Ok(document) = serde_json::to_vec(&saved) else {
            return false;
        };
        if document.len() > 128 * 1024 {
            self.status = "Editor layout exceeds its 128 KiB limit".into();
            return true;
        }
        if document == self.editor_layout.document {
            return false;
        }
        if self.editor_layout.file.is_none() {
            self.editor_layout.file = self.layout_file().ok();
        }
        if self.editor_layout.writer.is_none()
            && let Some(file) = self.editor_layout.file.clone()
        {
            self.editor_layout.writer = Some(super::state_file::Writer::new(file));
        }
        if let Some(writer) = &self.editor_layout.writer {
            match writer.submit(document.clone()) {
                Ok(()) => self.editor_layout.document = document,
                Err(e) => self.status = format!("Editor layout save failed: {e}"),
            }
        }
        false
    }
}
pub(super) fn render_inactive(
    frame: &mut ratatui::Frame<'_>,
    state: &DevTuiState,
    area: ratatui::layout::Rect,
) {
    use ratatui::{
        style::{Color, Style},
        widgets::{Block, Borders, Paragraph},
    };
    let slot = &state.editor_layout.slots[1 - state.editor_layout.active];
    let Some(buffer) = &state.editor_layout.inactive else {
        return;
    };
    let text =
        super::file_view::render_editor(&buffer.path, &buffer.content, slot.selection.as_ref());
    let title = format!(
        " PANE {} · {} · Ln {} Col {}{} ",
        2 - state.editor_layout.active,
        buffer.path,
        slot.position.line,
        slot.position.column,
        if buffer.dirty { " · unsaved" } else { "" }
    );
    frame.render_widget(
        Paragraph::new(text)
            .scroll((
                slot.position.scroll_line.min(u16::MAX as usize) as u16,
                slot.position.scroll_column.min(u16::MAX as usize) as u16,
            ))
            .block(Block::default().borders(Borders::ALL).title(title))
            .style(Style::default().fg(glass_tui::theme::workspace::colors().muted)),
        area,
    );
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn panes_retain_independent_positions_and_restore_layout() {
        let root = std::env::temp_dir().join(crate::thread_store::random_id("panes").unwrap());
        std::fs::create_dir(&root).unwrap();
        std::fs::write(root.join("a.rs"), "a\nb\nc\n").unwrap();
        std::fs::write(root.join("b.rs"), "other\n").unwrap();
        {
            let mut s =
                DevTuiState::open_for_tui(&root, glass_browser::cli::args::TuiLayout::Desktop)
                    .unwrap();
            s.activate_editor_position(
                &Position {
                    path: "a.rs".into(),
                    line: 2,
                    column: 2,
                    ..Position::default()
                },
                None,
            )
            .unwrap();
            s.editor_layout_action("split").unwrap();
            s.editor_layout_action("other").unwrap();
            s.activate_editor_position(
                &Position {
                    path: "b.rs".into(),
                    line: 1,
                    column: 3,
                    ..Position::default()
                },
                None,
            )
            .unwrap();
            let workspace = s.workspace.clone();
            let guard = workspace.lock().unwrap();
            assert!(s.editor_layout_action("other").unwrap().contains("queued"));
            assert_eq!(s.focused_editor_path, "b.rs");
            assert!(!s.tick_editor_layout());
            drop(guard);
            assert!(s.tick_editor_layout());
            assert_eq!(s.focused_editor_path, "a.rs");
            assert_eq!(s.focused_editor_line, 2);
            s.editor_layout.last_tick = None;
            s.tick_editor_layout();
        }
        let mut s =
            DevTuiState::open_for_tui(&root, glass_browser::cli::args::TuiLayout::Desktop).unwrap();
        assert!(s.editor_layout.split);
        assert_eq!(s.focused_editor_path, "a.rs");
        assert_eq!(s.focused_editor_line, 2);
        s.files.clear();
        s.show_surface(super::super::state::DevSurface::Code);
        assert_eq!(s.pending_open_file.as_deref(), Some("a.rs"));
        s.files = vec!["b.rs".into(), "a.rs".into()];
        s.flush_pending_open_file();
        assert_eq!(s.focused_editor_path, "a.rs");
        assert_eq!(s.focused_editor_line, 2);
        s.editor_layout_action("other").unwrap();
        assert_eq!(s.focused_editor_path, "b.rs");
        assert_eq!(s.focused_editor_column, 3);
        drop(s);
        std::fs::remove_dir_all(root).unwrap();
    }
}
