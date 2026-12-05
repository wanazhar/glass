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
#[derive(Clone)]
pub(super) struct Document {
    pub path: String,
    pub dirty: bool,
    line: u32,
    column: u32,
    selection: Option<TextSelection>,
}

#[cfg(test)]
impl Document {
    pub(super) fn test(path: &str, dirty: bool) -> Self {
        Self {
            path: path.into(),
            dirty,
            line: 1,
            column: 1,
            selection: None,
        }
    }
}
#[derive(Default)]
pub(super) struct View {
    pub split: bool,
    pub active: usize,
    pub documents: Vec<Document>,
    positions: std::collections::BTreeMap<String, Position>,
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
    if !view.split || area.width < 60 || area.height < 12 {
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
        self.documents = buffers
            .iter()
            .map(|b| Document {
                path: b.path.clone(),
                dirty: b.dirty,
                line: b.cursor_line,
                column: b.cursor_column,
                selection: b.selection.clone(),
            })
            .collect();
        let path = &self.slots[1 - self.active].position.path;
        self.inactive = buffers.iter().find(|b| &b.path == path).cloned();
    }
}
impl DevTuiState {
    pub(super) fn remember_editor_document(&mut self) {
        if !self.focused_editor_path.is_empty() {
            let position = View::current(self);
            self.editor_layout
                .positions
                .insert(position.path.clone(), position);
        }
    }
    pub(super) fn switch_editor_document(&mut self, index: usize) -> Result<String, String> {
        let document = self
            .editor_layout
            .documents
            .get(index)
            .cloned()
            .ok_or("Document is no longer open")?;
        self.remember_editor_document();
        let position = self
            .editor_layout
            .positions
            .get(&document.path)
            .cloned()
            .unwrap_or(Position {
                path: document.path.clone(),
                line: document.line,
                column: document.column,
                ..Position::default()
            });
        self.activate_editor_position(&position, document.selection)?;
        self.editor_engine.enter_normal();
        self.code_assist.snippet = None;
        if let Some(file) = self.files.iter().position(|path| path == &document.path) {
            self.selected_file = file;
        }
        self.surface = super::state::DevSurface::Code;
        self.code_edit_mode = true;
        Ok(format!("Opened {}", document.path))
    }
    pub(super) fn open_document_picker(&mut self) {
        self.open_file_picker();
        self.file_picker_buffers = true;
        for document in &self.editor_layout.documents {
            if !self.files.contains(&document.path) {
                self.files.push(document.path.clone());
            }
        }
        self.status = "Open files · select a document · Enter open · Esc back".into();
    }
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
    pub(super) fn close_editor_document_action(&mut self, action: &str) -> Result<String, String> {
        if action == "close-cancel" {
            let Some(path) = self.close_document_prompt.take() else {
                return Err("No document close is waiting for cancellation".into());
            };
            self.status = format!("Close canceled · {path} remains open");
            return Ok(self.status.clone());
        }
        if !matches!(action, "close" | "close-save" | "close-discard") {
            return Err("Unknown close-document action".into());
        }
        let path = self
            .close_document_prompt
            .clone()
            .unwrap_or_else(|| self.focused_editor_path.clone());
        if path.is_empty() {
            return Err("Open a document before closing it".into());
        }
        let dirty = {
            let workspace = self.ws()?;
            workspace
                .project()
                .buffer(&path)
                .map(|buffer| buffer.dirty)
                .ok_or_else(|| format!("document {path} is not open"))?
        };
        if action == "close" {
            if dirty {
                self.close_document_prompt = Some(path.clone());
                let message = format!(
                    "Close {path}? unsaved changes · editor close-save saves · editor close-discard discards · editor close-cancel keeps it open"
                );
                self.status = message.clone();
                return Ok(message);
            }
            return self.close_editor_document_now(&path);
        }
        if action == "close-save" && dirty {
            self.ws_mut()?
                .project_mut()
                .save_buffer(&path)
                .map_err(|error| error.to_string())?;
        }
        self.close_editor_document_now(&path)
    }

    fn close_editor_document_now(&mut self, path: &str) -> Result<String, String> {
        let closing_focused = self.focused_editor_path == path;
        let documents = self.editor_layout.documents.clone();
        let closing_index = documents.iter().position(|document| document.path == path);
        let neighbor = closing_index.and_then(|index| {
            if documents.len() < 2 {
                None
            } else if index > 0 {
                documents.get(index - 1)
            } else {
                documents.get(index + 1)
            }
        });
        let neighbor_position = neighbor.map(|document| {
            self.editor_layout
                .positions
                .get(&document.path)
                .cloned()
                .unwrap_or(Position {
                    path: document.path.clone(),
                    line: document.line,
                    column: document.column,
                    ..Position::default()
                })
        });
        let neighbor_selection = neighbor.and_then(|document| document.selection.clone());
        let was_editing = self.code_edit_mode;
        let closed = self
            .ws_mut()?
            .project_mut()
            .close_buffer(path)
            .map_err(|error| error.to_string())?;
        let closed_path = closed.path.clone();
        self.close_document_prompt = None;
        self.editor_layout.positions.remove(&closed_path);

        let mut collapse_split = false;
        for slot in &mut self.editor_layout.slots {
            if slot.position.path == closed_path {
                slot.position = Position::default();
                slot.engine = None;
                slot.snippet = None;
                slot.selection = None;
                slot.hash.clear();
                collapse_split = true;
            }
        }
        if collapse_split {
            self.editor_layout.split = false;
            self.editor_layout.active = 0;
            self.editor_layout.slots[1] = Slot::default();
        }
        self.editor_layout.inactive = None;
        if self
            .editor_layout
            .pending_focus
            .as_ref()
            .is_some_and(|(pending, _)| pending == &closed_path)
        {
            self.editor_layout.pending_focus = None;
        }

        if closing_focused {
            if let Some(position) = neighbor_position {
                self.activate_editor_position(&position, neighbor_selection)?;
                self.editor_engine.enter_normal();
                self.code_assist.snippet = None;
                self.code_edit_mode = was_editing;
                self.surface = super::state::DevSurface::Code;
            } else {
                self.editor_buffer_index = 0;
                self.refresh_editor_projection();
                self.code_edit_mode = false;
                self.surface = super::state::DevSurface::Code;
            }
        } else {
            self.refresh_editor_projection();
        }
        self.editor_layout.last_tick = None;
        self.tick_editor_layout();
        let message = format!(
            "Closed {closed_path} · {} open documents",
            self.editor_layout.documents.len()
        );
        self.status = message.clone();
        Ok(message)
    }

    pub(super) fn restore_editor_layout(&mut self) {
        let result = || -> Result<Option<Saved>, String> {
            let path = self.layout_file()?;
            super::state_file::read(&path, 128 * 1024)
        };
        let saved = match result() {
            Ok(Some(saved)) if saved.version == 1 && saved.active < 2 => saved,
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
        self.editor_layout.positions = saved
            .tabs
            .iter()
            .map(|p| (p.path.clone(), p.clone()))
            .collect();
        let mut positions = saved.tabs.clone();
        positions.extend(saved.panes.iter().cloned());
        for position in &positions {
            if position.path.is_empty() || admitted.contains(&position.path) {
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
        self.editor_layout
            .positions
            .insert(position.path.clone(), position.clone());
        let active = self.editor_layout.active;
        self.editor_layout.slots[active].position = position;
        let tabs = match self.workspace.try_lock() {
            Ok(ws) => ws
                .project()
                .buffers()
                .map(|b| {
                    let mut position = self
                        .editor_layout
                        .positions
                        .get(&b.path)
                        .cloned()
                        .unwrap_or_default();
                    position.path = b.path.clone();
                    position.line = b.cursor_line;
                    position.column = b.cursor_column;
                    position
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
    use ratatui::{style::Style, widgets::Paragraph};
    let slot = &state.editor_layout.slots[1 - state.editor_layout.active];
    let fallback;
    let buffer = if let Some(buffer) = &state.editor_layout.inactive {
        buffer
    } else {
        fallback = state
            .workspace
            .try_lock()
            .ok()
            .and_then(|workspace| workspace.project().buffer(&slot.position.path).cloned());
        let Some(buffer) = &fallback else {
            return;
        };
        buffer
    };
    let decorations = super::file_view::EditorDecorations {
        semantic: &[],
        marks: &[],
        inlays: &[],
        extra_selections: &[],
    };
    let mut text = super::file_view::render_editable_source(
        &buffer.path,
        &buffer.content,
        0,
        0,
        slot.selection.as_ref(),
        &decorations,
    );
    super::file_view::expand_source_tabs(&mut text);
    let title = format!(
        " PANE {} · INACTIVE · {} · Ln {} Col {}{} ",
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
            .block(glass_tui::theme::workspace::pane(title))
            .style(Style::default().fg(glass_tui::theme::workspace::colors().muted)),
        area,
    );
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn document_switching_retains_dirty_text_selection_and_position() {
        let root = std::env::temp_dir().join(crate::thread_store::random_id("documents").unwrap());
        std::fs::create_dir(&root).unwrap();
        std::fs::write(root.join("a.rs"), "a\nb\nc\n").unwrap();
        std::fs::write(root.join("b.rs"), "other\n").unwrap();
        let mut state =
            DevTuiState::open_for_tui(&root, glass_browser::cli::args::TuiLayout::Desktop).unwrap();
        state.open_path("a.rs").unwrap();
        let selection = TextSelection {
            anchor: crate::development::TextPosition { line: 2, column: 1 },
            active: crate::development::TextPosition { line: 2, column: 2 },
        };
        {
            let mut ws = state.workspace.lock().unwrap();
            let project = ws.project_mut();
            project
                .edit_buffer("a.rs", "a\nb changed\nc\n".into(), Actor::local())
                .unwrap();
            project.set_buffer_cursor("a.rs", 2, 2).unwrap();
            project
                .set_buffer_selection("a.rs", Some(selection.clone()), Actor::local())
                .unwrap();
        }
        state.refresh_editor_projection();
        state.editor_scroll_line = 1;
        state.open_path("b.rs").unwrap();
        let index = state
            .editor_layout
            .documents
            .iter()
            .position(|d| d.path == "a.rs")
            .unwrap();
        state.switch_editor_document(index).unwrap();
        assert_eq!(state.focused_editor_path, "a.rs");
        assert_eq!(state.focused_editor_line, 2);
        assert_eq!(state.focused_editor_column, 2);
        assert_eq!(state.focused_editor_selection, Some(selection));
        assert!(state.focused_editor_dirty);
        assert!(state.focused_editor_content.contains("b changed"));
        let workspace = state.workspace.clone();
        let guard = workspace.lock().unwrap();
        assert!(state.switch_editor_document(1 - index).is_err());
        assert_eq!(state.focused_editor_path, "a.rs");
        drop(guard);
        state.open_document_picker();
        assert_eq!(state.file_picker_matches().len(), 2);
        drop(state);
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn documents_beyond_the_first_32_remain_reachable_and_restorable() {
        let root = std::env::temp_dir().join(crate::thread_store::random_id("many-docs").unwrap());
        std::fs::create_dir(&root).unwrap();
        for index in 0..40 {
            std::fs::write(root.join(format!("f{index:02}.rs")), "x\n").unwrap();
        }
        {
            let mut state =
                DevTuiState::open_for_tui(&root, glass_browser::cli::args::TuiLayout::Desktop)
                    .unwrap();
            for index in 0..40 {
                state.open_path(&format!("f{index:02}.rs")).unwrap();
            }
            assert_eq!(state.editor_layout.documents.len(), 40);
            state.open_path("f00.rs").unwrap();
            let index = state
                .editor_layout
                .documents
                .iter()
                .position(|document| document.path == "f39.rs")
                .expect("file 40 remains in document model");
            state.switch_editor_document(index).unwrap();
            assert_eq!(state.focused_editor_path, "f39.rs");
            state.editor_layout.last_tick = None;
            state.tick_editor_layout();
        }
        let mut state =
            DevTuiState::open_for_tui(&root, glass_browser::cli::args::TuiLayout::Desktop).unwrap();
        let index = state
            .editor_layout
            .documents
            .iter()
            .position(|document| document.path == "f39.rs")
            .expect("file 40 survives layout restore");
        state.open_document_picker();
        let matches = state.file_picker_matches();
        assert!(
            matches
                .iter()
                .any(|file_index| state.files[*file_index] == "f39.rs"),
            "file 40 remains reachable through Open Files: {matches:?}"
        );
        state.switch_editor_document(index).unwrap();
        assert_eq!(state.focused_editor_path, "f39.rs");
        drop(state);
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn close_document_lifecycle_requires_dirty_resolution() {
        let root = std::env::temp_dir().join(crate::thread_store::random_id("close-doc").unwrap());
        std::fs::create_dir(&root).unwrap();
        std::fs::write(root.join("a.rs"), "original\n").unwrap();
        std::fs::write(root.join("b.rs"), "neighbor\n").unwrap();
        let mut state =
            DevTuiState::open_for_tui(&root, glass_browser::cli::args::TuiLayout::Desktop).unwrap();
        state.open_path("b.rs").unwrap();
        state.open_path("a.rs").unwrap();
        {
            let workspace = state.workspace.clone();
            let mut workspace = workspace.lock().unwrap();
            workspace
                .project_mut()
                .edit_buffer("a.rs", "dirty memory\n".into(), Actor::local())
                .unwrap();
        }
        state.refresh_editor_projection();

        let message = crate::tui::command::execute(&mut state, "editor close").unwrap();
        assert!(message.contains("unsaved changes"), "{message}");
        assert_eq!(state.close_document_prompt.as_deref(), Some("a.rs"));
        assert!(
            state
                .workspace
                .lock()
                .unwrap()
                .project()
                .buffer("a.rs")
                .is_some_and(|buffer| buffer.content == "dirty memory\n"),
            "dirty text is preserved until a resolution"
        );
        crate::tui::command::execute(&mut state, "editor close-cancel").unwrap();
        assert!(state.close_document_prompt.is_none());
        assert!(
            state
                .workspace
                .lock()
                .unwrap()
                .project()
                .buffer("a.rs")
                .is_some_and(|buffer| buffer.content == "dirty memory\n")
        );

        crate::tui::command::execute(&mut state, "editor close").unwrap();
        crate::tui::command::execute(&mut state, "editor close-discard").unwrap();
        assert!(
            state
                .workspace
                .lock()
                .unwrap()
                .project()
                .buffer("a.rs")
                .is_none()
        );
        assert!(
            !state
                .editor_layout
                .documents
                .iter()
                .any(|document| document.path == "a.rs")
        );
        assert_eq!(state.focused_editor_path, "b.rs");

        state.open_path("a.rs").unwrap();
        assert_eq!(state.focused_editor_content, "original\n");
        {
            let workspace = state.workspace.clone();
            let mut workspace = workspace.lock().unwrap();
            workspace
                .project_mut()
                .edit_buffer("a.rs", "saved close\n".into(), Actor::local())
                .unwrap();
        }
        state.refresh_editor_projection();
        crate::tui::command::execute(&mut state, "editor close").unwrap();
        crate::tui::command::execute(&mut state, "editor close-save").unwrap();
        assert_eq!(
            std::fs::read_to_string(root.join("a.rs")).unwrap(),
            "saved close\n"
        );
        assert!(
            state
                .workspace
                .lock()
                .unwrap()
                .project()
                .buffer("a.rs")
                .is_none()
        );
        drop(state);
        std::fs::remove_dir_all(root).unwrap();
    }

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
