//! Content-pinned document structure and semantic colors, shared by both editor views.
use super::{file_view, state::DevTuiState};
use crate::development::EditorBuffer;
use ratatui::{
    layout::Rect,
    style::{Modifier, Style},
    text::{Line, Span, Text},
    widgets::{Clear, Paragraph},
};
use serde_json::{Value, json};
use std::{
    collections::BTreeSet,
    sync::mpsc::{Receiver, TryRecvError},
    time::{Duration, Instant},
};

#[derive(Clone, Debug)]
pub(crate) struct Semantic {
    pub line: u32,
    pub start: usize,
    pub end: usize,
    pub style: Style,
}
#[derive(Clone, Debug)]
struct Symbol {
    name: String,
    kind: &'static str,
    line: u32,
    column: u32,
    depth: usize,
}
impl View {
    pub(super) fn refresh_theme(&mut self) {
        self.pending = None;
        if let Some(data) = &mut self.data {
            data.tokens.clear();
        }
        self.requested = self.enabled;
    }
}
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub(super) struct Fold {
    pub start: u32,
    pub end: u32,
}
pub(super) struct Document {
    path: String,
    content: String,
    symbols: Vec<Symbol>,
    folds: Vec<Fold>,
    tokens: Vec<Semantic>,
    notice: String,
}
pub(super) enum Request {
    Load(Box<EditorBuffer>),
    Jump {
        path: String,
        content: String,
        line: u32,
        column: u32,
    },
}
pub(super) enum Response {
    Loaded(Document),
    Jumped(usize),
}
pub(super) fn execute(
    ws: &mut crate::workspace::DevelopmentWorkspace,
    request: Request,
) -> Result<Response, String> {
    match request {
        Request::Load(buffer) => load(ws, *buffer).map(Response::Loaded),
        Request::Jump {
            path,
            content,
            line,
            column,
        } => {
            let p = ws.project_mut();
            if p.buffer_or_file_content(&path).map_err(|e| e.to_string())? != content {
                return Err("Source changed before symbol navigation; refresh the outline".into());
            }
            p.set_buffer_cursor(&path, line, column)
                .map_err(|e| e.to_string())?;
            let index = p
                .buffers()
                .position(|b| b.path == path)
                .ok_or("Symbol buffer was closed")?;
            Ok(Response::Jumped(index))
        }
    }
}
#[derive(Default)]
pub(super) struct View {
    pub focus: bool,
    pub outline: bool,
    enabled: bool,
    requested: bool,
    pending: Option<Receiver<Result<Response, String>>>,
    data: Option<Document>,
    collapsed: BTreeSet<Fold>,
    selection: usize,
    notice: String,
    observed: (String, String),
    changed: Option<Instant>,
    failed: bool,
    after: Option<String>,
}
fn supported(value: &Value) -> bool {
    value == true || value.is_object()
}
fn scalar(text: &str, units: usize) -> Result<usize, String> {
    let mut utf16 = 0;
    for (index, c) in text.chars().enumerate() {
        if utf16 == units {
            return Ok(index);
        }
        utf16 += c.len_utf16();
        if utf16 > units {
            return Err("Semantic token splits a UTF-16 character".into());
        }
    }
    if utf16 == units {
        Ok(text.chars().count())
    } else {
        Err("Semantic token extends beyond its line".into())
    }
}
fn semantic(content: &str, legend: &Value, value: &Value) -> Result<Vec<Semantic>, String> {
    let Some(data) = value["data"].as_array() else {
        return Ok(Vec::new());
    };
    if data.len() > 65536 * 5 || data.len() % 5 != 0 {
        return Err("Invalid or oversized semantic token response".into());
    }
    let lines: Vec<_> = content.split('\n').collect();
    let types = legend["tokenTypes"]
        .as_array()
        .ok_or("Semantic token legend is missing")?;
    let modifiers = legend["tokenModifiers"].as_array();
    let (mut line, mut character) = (0usize, 0usize);
    let mut result = Vec::new();
    for tuple in data.as_chunks::<5>().0 {
        let mut n = [0usize; 5];
        for (out, v) in n.iter_mut().zip(tuple) {
            *out = v
                .as_u64()
                .and_then(|n| usize::try_from(n).ok())
                .filter(|n| *n <= u32::MAX as usize)
                .ok_or("Invalid semantic token integer")?;
        }
        line = line.checked_add(n[0]).ok_or("Semantic line overflow")?;
        character = if n[0] == 0 {
            character
                .checked_add(n[1])
                .ok_or("Semantic column overflow")?
        } else {
            n[1]
        };
        let source = lines
            .get(line)
            .ok_or("Semantic line is outside the document")?;
        let start = scalar(source, character)?;
        let end = scalar(
            source,
            character
                .checked_add(n[2])
                .ok_or("Semantic length overflow")?,
        )?;
        if n[2] == 0
            || result
                .last()
                .is_some_and(|t: &Semantic| t.line == line as u32 + 1 && t.end > start)
        {
            return Err("Empty or overlapping semantic tokens".into());
        }
        let kind = types
            .get(n[3])
            .and_then(Value::as_str)
            .ok_or("Semantic token type is outside its legend")?;
        let color = match kind {
            "namespace" | "type" | "class" | "enum" | "interface" | "struct" | "typeParameter" => {
                glass_tui::theme::workspace::colors().success
            }
            "function" | "method" => glass_tui::theme::workspace::colors().function,
            "parameter" | "variable" | "property" | "enumMember" => {
                glass_tui::theme::workspace::colors().number
            }
            "keyword" | "modifier" | "operator" => glass_tui::theme::workspace::colors().keyword,
            "string" | "regexp" => glass_tui::theme::workspace::colors().string,
            "number" => glass_tui::theme::workspace::colors().number,
            "comment" => glass_tui::theme::workspace::colors().muted,
            _ => continue,
        };
        let mut style = Style::default().fg(color);
        if let Some(mods) = modifiers {
            for (bit, m) in mods.iter().take(32).enumerate() {
                if n[4] & (1usize << bit) == 0 {
                    continue;
                }
                match m.as_str().unwrap_or("") {
                    "declaration" | "definition" => style = style.add_modifier(Modifier::BOLD),
                    "readonly" => style = style.add_modifier(Modifier::ITALIC),
                    "deprecated" => style = style.add_modifier(Modifier::CROSSED_OUT),
                    _ => {}
                }
            }
        }
        result.push(Semantic {
            line: line as u32 + 1,
            start,
            end,
            style,
        });
    }
    Ok(result)
}
fn symbol_kind(value: &Value) -> &'static str {
    match value.as_u64() {
        Some(5) => "class",
        Some(6) => "method",
        Some(7) => "property",
        Some(8) => "field",
        Some(9) => "ctor",
        Some(10) => "enum",
        Some(11) => "interface",
        Some(12) => "fn",
        Some(13) => "var",
        Some(14) => "const",
        Some(22) => "member",
        Some(23) => "struct",
        Some(26) => "type",
        _ => "symbol",
    }
}

fn symbols(value: &Value, uri: &str, content: &str, depth: usize, result: &mut Vec<Symbol>) {
    if depth > 16 {
        return;
    }
    for item in value.as_array().into_iter().flatten().take(512) {
        if result.len() >= 512 {
            break;
        }
        if item["location"]["uri"].as_str().is_some_and(|v| v != uri) {
            continue;
        }
        let position = item
            .get("selectionRange")
            .or_else(|| item.get("range"))
            .unwrap_or(&item["location"]["range"]);
        let Some(line) = position["start"]["line"]
            .as_u64()
            .and_then(|n| usize::try_from(n).ok())
        else {
            continue;
        };
        let Some(source) = content.split('\n').nth(line) else {
            continue;
        };
        let Some(units) = position["start"]["character"]
            .as_u64()
            .and_then(|n| usize::try_from(n).ok())
        else {
            continue;
        };
        let Ok(column) = scalar(source, units) else {
            continue;
        };
        let Some(name) = item["name"].as_str() else {
            continue;
        };
        result.push(Symbol {
            name: name.chars().filter(|c| !c.is_control()).take(240).collect(),
            kind: symbol_kind(&item["kind"]),
            line: line as u32 + 1,
            column: column as u32 + 1,
            depth,
        });
        symbols(&item["children"], uri, content, depth + 1, result);
    }
}
pub(super) fn load(
    ws: &mut crate::workspace::DevelopmentWorkspace,
    buffer: EditorBuffer,
) -> Result<Document, String> {
    if buffer.content.len() > 2 * 1024 * 1024 {
        return Err("Document structure supports files up to 2 MiB".into());
    }
    if ws
        .project()
        .buffer_or_file_content(&buffer.path)
        .map_err(|e| e.to_string())?
        != buffer.content
    {
        return Err("Code changed before structure collection".into());
    }
    let name = crate::language_routes::resolve(ws, &buffer.path)?;
    let client = ws.language().client_mut(&name).map_err(|e| e.to_string())?;
    let caps = client.editor_capabilities();
    let uri = client
        .sync_document_with_content(&buffer.path, &buffer.content)
        .map_err(|e| e.to_string())?
        .uri;
    let mut doc = Document {
        path: buffer.path,
        content: buffer.content,
        symbols: Vec::new(),
        folds: Vec::new(),
        tokens: Vec::new(),
        notice: String::new(),
    };
    let mut notices = Vec::new();
    for (key, method) in [
        ("documentSymbolProvider", "textDocument/documentSymbol"),
        ("foldingRangeProvider", "textDocument/foldingRange"),
        ("semanticTokensProvider", "textDocument/semanticTokens/full"),
    ] {
        if !supported(&caps[key])
            || (key == "semanticTokensProvider" && !supported(&caps[key]["full"]))
        {
            continue;
        }
        let value = match ws.language().raw_request(
            &name,
            "local",
            method,
            json!({"textDocument":{"uri":uri}}),
            Duration::from_secs(5),
        ) {
            Ok(r) => r.result,
            Err(e) => {
                notices.push(e.to_string());
                continue;
            }
        };
        match key {
            "documentSymbolProvider" => symbols(&value, &uri, &doc.content, 0, &mut doc.symbols),
            "foldingRangeProvider" => {
                let count = doc.content.split('\n').count() as u64;
                for item in value.as_array().into_iter().flatten().take(4096) {
                    if let (Some(start), Some(end)) =
                        (item["startLine"].as_u64(), item["endLine"].as_u64())
                        && start < end
                        && end < count
                    {
                        doc.folds.push(Fold {
                            start: start as u32 + 1,
                            end: end as u32 + 1,
                        });
                    }
                }
                doc.folds.sort();
                doc.folds.dedup();
            }
            _ => match semantic(&doc.content, &caps[key]["legend"], &value) {
                Ok(tokens) => doc.tokens = tokens,
                Err(e) => notices.push(e),
            },
        }
    }
    doc.notice = if notices.is_empty() {
        format!(
            "{} symbols · {} folds · {} semantic tokens",
            doc.symbols.len(),
            doc.folds.len(),
            doc.tokens.len()
        )
    } else {
        notices.join(" · ")
    };
    Ok(doc)
}
impl DevTuiState {
    pub(super) fn structure_action(&mut self, action: &str) {
        self.code_structure.enabled = true;
        match action {
            "outline" => {
                self.code_structure.outline = true;
                self.code_structure.focus = true;
            }
            "hide" => {
                self.code_structure.outline = false;
                self.code_structure.focus = false;
            }
            "refresh" => self.code_structure.requested = true,
            "unfold" => {
                self.code_structure.collapsed.clear();
                self.editor_scroll_line = 0;
            }
            "fold" | "fold-all" => {
                if self.structure_valid() {
                    self.apply_fold(action);
                } else {
                    self.code_structure.after = Some(action.into());
                    self.code_structure.requested = true;
                }
            }
            _ => {}
        }
        self.status = "Code structure · language results refresh after edits".into();
    }
    fn apply_fold(&mut self, action: &str) {
        let Some(doc) = &self.code_structure.data else {
            return;
        };
        if action == "fold-all" {
            self.code_structure.collapsed = doc
                .folds
                .iter()
                .filter(|f| {
                    !(self.focused_editor_line > f.start && self.focused_editor_line <= f.end)
                })
                .cloned()
                .collect();
        } else if let Some(fold) = doc
            .folds
            .iter()
            .filter(|f| f.start <= self.focused_editor_line && self.focused_editor_line <= f.end)
            .min_by_key(|f| f.end - f.start)
            .cloned()
        {
            // Retain the caret's actual source location when folding from inside a block.
            if self.focused_editor_line != fold.start {
                self.status = "Move to the block's first line to collapse it".into();
                return;
            }
            if !self.code_structure.collapsed.remove(&fold) {
                self.code_structure.collapsed.insert(fold);
            }
        }
        self.editor_scroll_line = 0;
    }
    pub(super) fn structure_valid(&self) -> bool {
        self.code_structure.data.as_ref().is_some_and(|d| {
            d.path == self.focused_editor_path && d.content == self.focused_editor_content
        })
    }
    pub(super) fn semantic_colors(&self) -> &[Semantic] {
        if self.structure_valid() {
            &self.code_structure.data.as_ref().unwrap().tokens
        } else {
            &[]
        }
    }
    pub(super) fn collapsed_folds(&self) -> Vec<Fold> {
        if !self.structure_valid() {
            return Vec::new();
        }
        let mut merged: Vec<Fold> = Vec::new();
        for fold in
            self.code_structure.collapsed.iter().filter(|f| {
                !(self.focused_editor_line > f.start && self.focused_editor_line <= f.end)
            })
        {
            if let Some(last) = merged.last_mut().filter(|last| fold.start <= last.end) {
                last.end = last.end.max(fold.end);
            } else {
                merged.push(fold.clone());
            }
        }
        merged
    }
    pub(super) fn poll_code_structure(&mut self, worker: &super::snapshot::SnapshotWorker) -> bool {
        let v = &mut self.code_structure;
        if let Some(rx) = &v.pending {
            match rx.try_recv() {
                Ok(result) => {
                    v.pending = None;
                    match result {
                        Ok(Response::Jumped(index)) => {
                            v.focus = false;
                            self.editor_buffer_index = index;
                            self.refresh_editor_projection();
                            self.enter_code_edit_normal();
                            return true;
                        }
                        Ok(Response::Loaded(doc)) => {
                            v.notice = doc.notice.clone();
                            v.data = Some(doc);
                            v.collapsed.clear();
                            v.failed = false;
                        }
                        Err(e) => {
                            v.notice = e;
                            v.failed = true;
                        }
                    }
                    if self.structure_valid()
                        && let Some(action) = self.code_structure.after.take()
                    {
                        self.apply_fold(&action);
                    }
                    return true;
                }
                Err(TryRecvError::Empty) => {}
                Err(_) => {
                    v.pending = None;
                    v.notice = "Language worker stopped".into();
                    v.failed = true;
                    return true;
                }
            }
        }
        let v = &mut self.code_structure;
        if !v.enabled || self.focused_editor_path.is_empty() {
            return false;
        }
        if v.observed.0 != self.focused_editor_path || v.observed.1 != self.focused_editor_content {
            v.observed = (
                self.focused_editor_path.clone(),
                self.focused_editor_content.clone(),
            );
            v.changed = Some(Instant::now());
            v.failed = false;
        }
        if v.pending.is_none()
            && (v.requested
                || (!v.failed
                    && v.changed
                        .is_some_and(|t| t.elapsed() > Duration::from_millis(600))))
        {
            v.requested = false;
            v.changed = None;
            if let Some(buffer) = self.focused_editor_buffer.clone() {
                match worker.code_structure(Request::Load(Box::new(buffer))) {
                    Ok(rx) => v.pending = Some(rx),
                    Err(e) => {
                        v.notice = e;
                        v.failed = true;
                    }
                }
                return true;
            }
        }
        false
    }
}
pub(super) fn key(
    state: &mut DevTuiState,
    worker: &super::snapshot::SnapshotWorker,
    code: crossterm::event::KeyCode,
) {
    use crossterm::event::KeyCode;
    let v = &mut state.code_structure;
    if v.pending.is_some() && code != KeyCode::Esc {
        return;
    }
    match code {
        KeyCode::Esc => v.focus = false,
        KeyCode::Char('r') => v.requested = true,
        KeyCode::Up | KeyCode::Char('k') => v.selection = v.selection.saturating_sub(1),
        KeyCode::Down | KeyCode::Char('j') => {
            v.selection = v.selection.saturating_add(1).min(
                v.data
                    .as_ref()
                    .map_or(0, |d| d.symbols.len().saturating_sub(1)),
            )
        }
        KeyCode::Enter => {
            if !state.structure_valid() {
                state.code_structure.notice = "Source changed; refresh the outline".into();
                return;
            }
            let Some(doc) = &state.code_structure.data else {
                return;
            };
            let Some(symbol) = doc.symbols.get(state.code_structure.selection).cloned() else {
                return;
            };
            let request = Request::Jump {
                path: doc.path.clone(),
                content: doc.content.clone(),
                line: symbol.line,
                column: symbol.column,
            };
            match worker.code_structure(request) {
                Ok(rx) => state.code_structure.pending = Some(rx),
                Err(e) => state.code_structure.notice = e,
            }
        }
        _ => {}
    }
}
pub(super) fn areas(state: &DevTuiState, area: Rect) -> (Rect, Rect) {
    if !state.code_structure.outline || area.width < 90 {
        return (area, Rect::default());
    }
    (
        Rect {
            width: area.width - 28,
            ..area
        },
        Rect {
            x: area.right() - 28,
            width: 28,
            ..area
        },
    )
}
pub(super) fn render(frame: &mut ratatui::Frame<'_>, state: &DevTuiState, area: Rect) {
    let v = &state.code_structure;
    let mut lines = Vec::new();
    if let Some(doc) = v.data.as_ref().filter(|_| state.structure_valid()) {
        let visible = usize::from(area.height.saturating_sub(5));
        for (i, symbol) in doc
            .symbols
            .iter()
            .enumerate()
            .skip(v.selection.saturating_sub(visible.saturating_sub(1)))
            .take(visible)
        {
            let selected = i == v.selection;
            let colors = glass_tui::theme::workspace::colors();
            lines.push(Line::from(vec![
                Span::styled(
                    if selected { "› " } else { "  " },
                    Style::default().fg(colors.accent_bright),
                ),
                Span::styled(
                    format!("{}[{}] ", "  ".repeat(symbol.depth.min(4)), symbol.kind),
                    Style::default()
                        .fg(if selected {
                            colors.number
                        } else {
                            colors.accent
                        })
                        .add_modifier(if selected {
                            Modifier::BOLD
                        } else {
                            Modifier::empty()
                        }),
                ),
                Span::styled(
                    format!("{} :{}", symbol.name, symbol.line),
                    Style::default().fg(if selected { colors.number } else { colors.text }),
                ),
            ]));
        }
        if doc.symbols.is_empty() {
            lines.push(Line::raw("No symbols reported"));
        }
    } else {
        lines.push(Line::raw("Waiting for current source"));
    }
    lines.push(Line::raw(if v.pending.is_some() {
        "Loading structure…"
    } else {
        &v.notice
    }));
    if v.focus {
        lines.push(Line::raw("j/k select · Enter source"));
        lines.push(Line::raw("r refresh · Esc editor"));
    }
    frame.render_widget(Clear, area);
    frame.render_widget(
        Paragraph::new(lines)
            .style(Style::default().bg(glass_tui::theme::workspace::colors().inset))
            .block(glass_tui::theme::workspace::pane(" OUTLINE ")),
        area,
    );
}
pub(super) fn overlay(frame: &mut ratatui::Frame<'_>, state: &DevTuiState, area: Rect) {
    let host = if state.code_edit_mode {
        area
    } else {
        super::render::code_editor_area(state, super::render::surface_area(state, area))
    };
    let active = super::editor_layout::active_area(state, host);
    let (_, dock) = areas(state, active);
    let modal = if dock.is_empty() {
        // A narrow outline owns the screen; source glyphs should not peek
        // around a workbench that has no floating-dialog outline.
        if state.code_edit_mode {
            area
        } else {
            super::render::screen_geometry(state, area).body
        }
    } else {
        dock
    };
    render(frame, state, modal);
}
/// Filter already styled rows. Continuation rows inherit their source line.
/// Return old visual row indices so cursor positions can use the same projection.
pub(super) fn project(text: &mut Text<'static>, folds: &[Fold]) -> Vec<usize> {
    if folds.is_empty() {
        return (0..text.lines.len()).collect();
    }
    let mut source = 0u32;
    let mut indices = Vec::new();
    let mut projected = Vec::new();
    for (index, mut row) in std::mem::take(&mut text.lines).into_iter().enumerate() {
        let gutter = row
            .spans
            .iter()
            .map(|s| s.content.as_ref())
            .take(32)
            .collect::<String>();
        let mut header = false;
        if let Some((prefix, _)) = gutter.split_once('│')
            && let Some(number) = prefix.split_whitespace().next_back().and_then(|s| {
                s.trim_start_matches(|c: char| !c.is_ascii_digit())
                    .parse::<u32>()
                    .ok()
            })
        {
            source = number;
            header = true;
        }
        let active = folds
            .partition_point(|f| f.start <= source)
            .checked_sub(1)
            .map(|index| &folds[index]);
        if active.is_some_and(|f| source > f.start && source <= f.end) {
            continue;
        }
        if header && let Some(f) = active.filter(|f| f.start == source) {
            row.spans.push(Span::styled(
                format!("  … {} lines", f.end - f.start),
                Style::default().fg(glass_tui::theme::workspace::colors().muted),
            ));
        }
        indices.push(index);
        projected.push(row);
    }
    text.lines = projected;
    indices
}
pub(super) fn visual_line(line: usize, folds: &[Fold]) -> usize {
    let hidden: usize = folds
        .iter()
        .map(|f| line.min(f.end as usize).saturating_sub(f.start as usize))
        .sum();
    line.saturating_sub(hidden)
}
pub(super) fn fold_wrapped(wrapped: &mut file_view::WrappedEditorSource, folds: &[Fold]) {
    if folds.is_empty() {
        return;
    }
    let indices = project(&mut wrapped.text, folds);
    if let Some(cursor) = &mut wrapped.cursor {
        cursor.row = indices.partition_point(|old| *old < cursor.row);
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn wrapped_folds_preserve_cursor_rows_after_hidden_source_lines() {
        let decorations = file_view::EditorDecorations {
            semantic: &[],
            marks: &[],
            inlays: &[],
            extra_selections: &[],
        };
        let source = "header words wrap across rows\nhidden body\nend\nnext";
        let mut wrapped = file_view::render_editable_source_wrapped(
            "sample.rs",
            source,
            4,
            1,
            None,
            20,
            &decorations,
        );
        fold_wrapped(&mut wrapped, &[Fold { start: 1, end: 3 }]);
        assert!(!wrapped.text.to_string().contains("hidden"));
        let cursor = wrapped.cursor.unwrap();
        assert!(wrapped.text.lines[cursor.row].to_string().contains("next"));
        assert_eq!(
            wrapped
                .text
                .lines
                .iter()
                .filter(|l| l.to_string().contains("… 2 lines"))
                .count(),
            1
        );
    }

    #[test]
    fn document_symbols_preserve_kind_and_outline_rows_are_textually_distinct() {
        let content = "fn calculate() {\n    let total = 1;\n}\n";
        let mut found = Vec::new();
        symbols(
            &json!([
                {"name":"calculate","kind":12,"range":{"start":{"line":0,"character":3}},"selectionRange":{"start":{"line":0,"character":3}},"children":[
                    {"name":"total","kind":13,"range":{"start":{"line":1,"character":8}},"selectionRange":{"start":{"line":1,"character":8}}}
                ]}
            ]),
            "file:///test.rs",
            content,
            0,
            &mut found,
        );
        assert_eq!(found.len(), 2);
        assert_eq!(found[0].kind, "fn");
        assert_eq!(found[1].kind, "var");
        for symbol in &found {
            let row = Line::from(vec![
                Span::raw(format!(
                    "{}[{}] ",
                    "  ".repeat(symbol.depth.min(4)),
                    symbol.kind
                )),
                Span::raw(format!("{} :{}", symbol.name, symbol.line)),
            ]);
            let text = row.to_string();
            assert!(text.contains(&format!("[{}]", symbol.kind)), "{text}");
            assert!(text.contains(&symbol.name), "{text}");
        }
        assert_ne!(found[0].kind, found[1].kind);
    }

    #[test]
    fn semantic_decoding_uses_utf16_legend_and_rejects_invalid_ranges() {
        let legend = json!({"tokenTypes":["function"],"tokenModifiers":["declaration"]});
        let tokens = semantic("😀demo", &legend, &json!({"data":[0,2,4,0,1]})).unwrap();
        assert_eq!((tokens[0].start, tokens[0].end), (1, 5));
        assert!(tokens[0].style.add_modifier.contains(Modifier::BOLD));
        assert!(semantic("😀demo", &legend, &json!({"data":[0,1,2,0,0]})).is_err());
        assert!(semantic("abc", &legend, &json!({"data":[0,0,4,0,0]})).is_err());
    }
    #[test]
    fn folding_projects_rows_and_continuations_without_changing_source() {
        let mut text = Text::from(vec![
            Line::raw("▶  1 │ header"),
            Line::raw("   2 │ hidden"),
            Line::raw("       continuation"),
            Line::raw("   3 │ end"),
            Line::raw("   4 │ next"),
        ]);
        let folds = [Fold { start: 1, end: 3 }];
        assert_eq!(project(&mut text, &folds), vec![0, 4]);
        assert_eq!(visual_line(3, &folds), 1);
        assert!(text.lines[0].to_string().contains("… 2 lines"));
    }
}
