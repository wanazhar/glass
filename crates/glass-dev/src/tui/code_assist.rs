//! Buffer-pinned language assistance; adapters never run on the render thread.
use crate::development::{Actor, TextPosition, TextSelection};
use serde_json::{Value, json};
use std::sync::{Arc, mpsc::Receiver};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Kind {
    Complete,
    Snippets,
    Signature,
    References,
    Implementations,
    Definition,
    Hover,
}
impl Kind {
    fn method(self) -> &'static str {
        match self {
            Self::Complete | Self::Snippets => "textDocument/completion",
            Self::Signature => "textDocument/signatureHelp",
            Self::References => "textDocument/references",
            Self::Implementations => "textDocument/implementation",
            Self::Definition => "textDocument/definition",
            Self::Hover => "textDocument/hover",
        }
    }
}
#[derive(Clone)]
pub(super) struct Capture {
    pub path: String,
    pub server: String,
    pub content: String,
    pub disk: String,
    pub position: TextPosition,
}
#[derive(Clone)]
pub(super) struct Candidate {
    pub label: String,
    pub detail: String,
    pub item: Value,
    /// Optional stable grouping key rendered as a section header in the picker.
    pub group: Option<String>,
}
pub(super) enum Request {
    Query(Kind, Capture),
    Apply(Arc<Capture>, Value),
    Details(Arc<Capture>, Value),
    Jump(Arc<Capture>, Value),
}
pub(super) enum Response {
    Items(Arc<Capture>, Vec<Candidate>),
    Text(String),
    Applied(Option<Snippet>),
    Details(Value),
    Locations(Arc<Capture>, Vec<Candidate>),
    Jumped(usize),
}
struct LocationCache {
    kind: Kind,
    capture: Arc<Capture>,
    rows: Vec<Candidate>,
    selection: usize,
    filter: String,
}
#[derive(Default)]
pub(super) struct View {
    pub open: bool,
    pub requested: Option<Kind>,
    pub kind: Option<Kind>,
    pub pending: Option<Receiver<Result<Response, String>>>,
    pub capture: Option<Arc<Capture>>,
    pub rows: Vec<Candidate>,
    pub selection: usize,
    pub filter: String,
    pub notice: Option<String>,
    pub text: String,
    pub scroll: u16,
    pub snippet: Option<Snippet>,
    saved_locations: Option<LocationCache>,
}
#[derive(Clone, Debug)]
pub(super) struct Snippet {
    pub path: String,
    text: String,
    ranges: Vec<std::ops::Range<usize>>,
    index: usize,
    model: super::snippets::Model,
    ids: Vec<u32>,
    start: usize,
    end: usize,
}

pub(super) fn documentation(value: &Value) -> String {
    let text = value
        .as_str()
        .or_else(|| value.get("value").and_then(Value::as_str));
    if let Some(text) = text {
        return text
            .lines()
            .filter(|line| !line.trim_start().starts_with("```"))
            .map(|line| line.trim_start_matches('#').trim_start().replace('`', ""))
            .collect::<Vec<_>>()
            .join("\n")
            .chars()
            .filter(|c| !c.is_control() || *c == '\n' || *c == '\t')
            .take(8192)
            .collect();
    }
    value.as_array().map_or_else(String::new, |items| {
        items
            .iter()
            .map(documentation)
            .collect::<Vec<_>>()
            .join("\n\n")
    })
}
fn byte(content: &str, value: &Value) -> Result<usize, String> {
    super::state::lsp_position_byte_offset(content, value)
}
fn protocol(content: &str, offset: usize) -> Value {
    let prefix = &content[..offset];
    let line = prefix.bytes().filter(|b| *b == b'\n').count();
    let character = prefix
        .rsplit('\n')
        .next()
        .unwrap_or_default()
        .encode_utf16()
        .count();
    json!({"line":line,"character":character})
}
#[cfg(test)]
pub(super) fn expand_snippet(input: &str) -> Result<(String, Vec<std::ops::Range<usize>>), String> {
    let expansion =
        super::snippets::Model::parse(input, std::collections::BTreeMap::new())?.expand()?;
    Ok((expansion.text, expansion.ranges))
}
fn completion_edit(capture: &Capture, item: &Value) -> Result<(String, Option<Snippet>), String> {
    if !item["command"].is_null() {
        return Err("Command-backed completions cannot be applied as text".into());
    }
    let cursor =
        crate::development::editor::text_position_offset(&capture.content, capture.position)
            .ok_or("Cursor is outside the buffer")?;
    let mut start = cursor;
    for (offset, c) in capture.content[..cursor].char_indices().rev() {
        if c.is_alphanumeric() || c == '_' {
            start = offset;
        } else {
            break;
        }
    }
    let edit = &item["textEdit"];
    let range = edit.get("range").or_else(|| edit.get("replace")).cloned().unwrap_or_else(|| json!({"start":protocol(&capture.content,start),"end":protocol(&capture.content,cursor)}));
    let raw = edit["newText"]
        .as_str()
        .or_else(|| item["insertText"].as_str())
        .or_else(|| item["label"].as_str())
        .ok_or("Completion has no text")?;
    let (text, ranges, ids, model) = if item["insertTextFormat"].as_u64() == Some(2) {
        let mut variables = super::snippets::variables(capture);
        if let Some(extra) = item["__glassVariables"].as_object() {
            for (key, value) in extra {
                if let Some(value) = value.as_str() {
                    variables.insert(key.clone(), value.into());
                }
            }
        }
        let model = super::snippets::Model::parse(raw, variables)?;
        let expanded = model.expand()?;
        (expanded.text, expanded.ranges, expanded.ids, Some(model))
    } else {
        (raw.into(), Vec::new(), Vec::new(), None)
    };
    let inserted_len = text.len();
    let main_start = byte(&capture.content, &range["start"])?;
    let mut shift: isize = 0;
    let mut edits = item["additionalTextEdits"]
        .as_array()
        .cloned()
        .unwrap_or_default();
    for edit in &edits {
        let start = byte(&capture.content, &edit["range"]["start"])?;
        let end = byte(&capture.content, &edit["range"]["end"])?;
        if start > end {
            return Err("Invalid additional edit range".into());
        }
        if end <= main_start {
            shift += edit["newText"]
                .as_str()
                .ok_or("Missing additional edit text")?
                .len() as isize
                - (end - start) as isize;
        }
    }
    edits.push(json!({"range":range,"newText":text}));
    let proposed = super::state::apply_lsp_text_edits(&capture.content, &edits)?;
    if proposed.len() > crate::development::MAX_BUFFER_BYTES {
        return Err("Completion exceeds buffer size".into());
    }
    let start = main_start
        .checked_add_signed(shift)
        .ok_or("Invalid completion offset")?;
    let snippet = (!ranges.is_empty()).then(|| Snippet {
        path: capture.path.clone(),
        text: proposed.clone(),
        ranges: ranges
            .into_iter()
            .map(|r| r.start + start..r.end + start)
            .collect(),
        index: 0,
        model: model.expect("snippet has a model"),
        ids,
        start,
        end: start + inserted_len,
    });
    Ok((proposed, snippet))
}
fn select_field(
    project: &mut crate::development::ProjectWorkspace,
    snippet: &Snippet,
) -> Result<(), String> {
    let range = &snippet.ranges[snippet.index];
    let anchor = crate::development::editor::text_position_at_offset(&snippet.text, range.start)
        .ok_or("Invalid snippet start")?;
    let active = crate::development::editor::text_position_at_offset(&snippet.text, range.end)
        .ok_or("Invalid snippet end")?;
    project
        .set_buffer_cursor(&snippet.path, active.line, active.column)
        .map_err(|e| e.to_string())?;
    project
        .set_buffer_selection(
            &snippet.path,
            Some(TextSelection { anchor, active }),
            Actor::local(),
        )
        .map_err(|e| e.to_string())?;
    Ok(())
}
pub(super) fn execute(
    workspace: &mut crate::workspace::DevelopmentWorkspace,
    request: Request,
) -> Result<Response, String> {
    match request {
        Request::Query(kind, mut capture) => {
            let project = workspace.project();
            if project
                .buffer_or_file_content(&capture.path)
                .map_err(|e| e.to_string())?
                != capture.content
            {
                return Err("Source changed before language request".into());
            }
            let documents: Vec<_> = project
                .buffers()
                .map(|b| (b.path.clone(), b.content.clone()))
                .collect();
            if documents.len() > 128
                || documents.iter().map(|(_, s)| s.len()).sum::<usize>() > 16 * 1024 * 1024
            {
                return Err("Language context exceeds workspace limits".into());
            }
            let snippets = if matches!(kind, Kind::Complete | Kind::Snippets) {
                super::project_snippets::read(
                    workspace.project().root(),
                    &capture,
                    kind == Kind::Snippets,
                )?
            } else {
                Vec::new()
            };
            if kind == Kind::Snippets {
                return Ok(Response::Items(Arc::new(capture), snippets));
            }
            let name = match crate::language_routes::resolve(workspace, &capture.path) {
                Ok(name) => name,
                Err(_) if kind == Kind::Complete && !snippets.is_empty() => {
                    return Ok(Response::Items(Arc::new(capture), snippets));
                }
                Err(e) => return Err(e),
            };
            let documents = crate::language_routes::documents(workspace, &name);
            capture.server = name.clone();
            let client = workspace
                .language()
                .client_mut(&name)
                .map_err(|e| e.to_string())?;
            for (path, text) in &documents {
                client
                    .sync_document_with_content(path, text)
                    .map_err(|e| e.to_string())?;
            }
            client
                .sync_document_with_content(&capture.path, &capture.content)
                .map_err(|e| e.to_string())?;
            let offset = crate::development::editor::text_position_offset(
                &capture.content,
                capture.position,
            )
            .ok_or("Invalid source position")?;
            let value = client
                .editor_request(
                    kind.method(),
                    &capture.path,
                    protocol(&capture.content, offset),
                )
                .map_err(|e| e.to_string())?
                .result;
            if kind == Kind::Hover {
                return Ok(Response::Text(documentation(&value["contents"])));
            }
            if matches!(
                kind,
                Kind::References | Kind::Implementations | Kind::Definition
            ) {
                return Ok(Response::Locations(
                    Arc::new(capture),
                    super::code_locations::rows(workspace.project(), &value),
                ));
            }
            if kind == Kind::Signature {
                let active = value["activeSignature"].as_u64().unwrap_or(0) as usize;
                let signature = &value["signatures"][active];
                return Ok(Response::Text(format!(
                    "{}\n\n{}",
                    signature["label"]
                        .as_str()
                        .unwrap_or("No signature reported"),
                    documentation(&signature["documentation"])
                )));
            }
            let items = value.as_array().or_else(|| value["items"].as_array());
            let mut rows: Vec<_> = items
                .into_iter()
                .flatten()
                .take(256)
                .filter(|item| item["command"].is_null())
                .filter_map(|item| {
                    let label = item["label"]
                        .as_str()?
                        .chars()
                        .filter(|c| !c.is_control())
                        .take(240)
                        .collect();
                    Some(Candidate {
                        label,
                        detail: format!(
                            "{}\n\n{}",
                            item["detail"].as_str().unwrap_or_default(),
                            documentation(&item["documentation"])
                        ),
                        item: item.clone(),
                        group: None,
                    })
                })
                .collect();
            rows.extend(snippets);
            rows.sort_by_key(|row| {
                row.item["sortText"]
                    .as_str()
                    .unwrap_or(&row.label)
                    .to_owned()
            });
            Ok(Response::Items(Arc::new(capture), rows))
        }
        Request::Jump(capture, item) => {
            super::code_locations::jump(workspace.project_mut(), &capture, &item)
                .map(Response::Jumped)
        }
        Request::Details(capture, item) => {
            if item["__glassProjectSnippet"] == true {
                return Ok(Response::Details(item));
            }
            let value = workspace
                .language()
                .client_mut(&capture.server)
                .map_err(|e| e.to_string())?
                .resolve_editor_completion(item)
                .map_err(|e| e.to_string())?;
            Ok(Response::Details(value))
        }
        Request::Apply(capture, item) => {
            let mut item = if item["__glassProjectSnippet"] == true {
                item
            } else {
                workspace
                    .language()
                    .client_mut(&capture.server)
                    .map_err(|e| e.to_string())?
                    .resolve_editor_completion(item)
                    .map_err(|e| e.to_string())?
            };
            let root = workspace.project().root();
            let selected = workspace
                .project()
                .selected_editor_text(&capture.path)
                .ok()
                .flatten()
                .unwrap_or_default();
            item["__glassVariables"] = json!({"TM_FILEPATH":root.join(&capture.path).to_string_lossy(),"TM_DIRECTORY":root.join(&capture.path).parent().map(|p|p.to_string_lossy().into_owned()).unwrap_or_default(),"WORKSPACE_NAME":root.file_name().map(|s|s.to_string_lossy().into_owned()).unwrap_or_default(),"TM_SELECTED_TEXT":selected});
            let project = workspace.project_mut();
            if project
                .buffer_or_file_content(&capture.path)
                .map_err(|e| e.to_string())?
                != capture.content
                || project
                    .read_file_snapshot(&capture.path)
                    .map_err(|e| e.to_string())?
                    != capture.disk
            {
                return Err("Source changed. Request completions again.".into());
            }
            if project.buffer(&capture.path).is_some_and(|buffer| {
                buffer.cursor_line != capture.position.line
                    || buffer.cursor_column != capture.position.column
            }) {
                return Err("Cursor moved. Request completions again.".into());
            }
            let (text, snippet) = completion_edit(&capture, &item)?;
            project
                .edit_buffer(&capture.path, text, Actor::local())
                .map_err(|e| e.to_string())?;
            if let Some(snippet) = &snippet {
                select_field(project, snippet)?;
            }
            Ok(Response::Applied(snippet))
        }
    }
}
impl View {
    pub fn indices(&self) -> Vec<usize> {
        let filter = self.filter.to_lowercase();
        self.rows
            .iter()
            .enumerate()
            .filter(|(_, r)| r.label.to_lowercase().contains(&filter))
            .map(|(i, _)| i)
            .collect()
    }
}
impl super::state::DevTuiState {
    fn remember_code_locations(&mut self) {
        if matches!(
            self.code_assist.kind,
            Some(Kind::References | Kind::Implementations | Kind::Definition)
        ) && let Some(capture) = self.code_assist.capture.clone()
        {
            self.code_assist.saved_locations = Some(LocationCache {
                kind: self.code_assist.kind.unwrap(),
                capture,
                rows: self.code_assist.rows.clone(),
                selection: self.code_assist.selection,
                filter: self.code_assist.filter.clone(),
            });
        }
    }
    pub(super) fn restore_code_locations(&mut self) {
        self.remember_code_locations();
        if let Some(cache) = &self.code_assist.saved_locations {
            self.code_assist.kind = Some(cache.kind);
            self.code_assist.capture = Some(cache.capture.clone());
            self.code_assist.rows = cache.rows.clone();
            self.code_assist.selection = cache.selection;
            self.code_assist.filter = cache.filter.clone();
            self.code_assist.text.clear();
            self.code_assist.notice = None;
            self.code_assist.requested = None;
            self.code_assist.pending = None;
            self.code_assist.open = true;
        } else {
            self.status = "No source location results yet".into();
        }
    }
    pub(super) fn open_code_assist(&mut self, kind: Kind) {
        self.remember_code_locations();
        self.code_assist.scroll = 0;
        self.code_assist.open = true;
        self.code_assist.requested = Some(kind);
        self.code_assist.kind = Some(kind);
        self.code_assist.notice = None;
        self.code_assist.rows.clear();
        self.code_assist.filter.clear();
        self.code_assist.selection = 0;
        self.code_assist.text.clear();
    }
    pub(super) fn poll_code_assist(&mut self, worker: &super::snapshot::SnapshotWorker) -> bool {
        use std::sync::mpsc::TryRecvError;
        if self.editor_input_pending() {
            return false;
        }
        let snippet_changed = self.sync_linked_snippet();
        if let Some(kind) = self.code_assist.requested.take() {
            let capture = self
                .workspace
                .try_lock()
                .map_err(|e| e.to_string())
                .and_then(|ws| {
                    Ok(Capture {
                        path: self.focused_editor_path.clone(),
                        server: String::new(),
                        content: self.focused_editor_content.clone(),
                        disk: ws
                            .project()
                            .read_file_snapshot(&self.focused_editor_path)
                            .map_err(|e| e.to_string())?,
                        position: TextPosition {
                            line: self.focused_editor_line,
                            column: self.focused_editor_column,
                        },
                    })
                });
            if capture
                .as_ref()
                .is_err_and(|error| error.contains("workspace busy"))
            {
                self.code_assist.requested = Some(kind);
                return false;
            }
            match capture.and_then(|capture| worker.code_assist(Request::Query(kind, capture))) {
                Ok(rx) => self.code_assist.pending = Some(rx),
                Err(e) => self.code_assist.notice = Some(e),
            }
            return true;
        }
        let Some(rx) = &self.code_assist.pending else {
            return snippet_changed;
        };
        let result = match rx.try_recv() {
            Ok(r) => r,
            Err(TryRecvError::Empty) => return false,
            Err(_) => Err("Language worker stopped".into()),
        };
        self.code_assist.pending = None;
        match result {
            Ok(Response::Items(capture, rows) | Response::Locations(capture, rows)) => {
                self.code_assist.capture = Some(capture);
                self.code_assist.rows = rows;
            }
            Ok(Response::Text(text)) => self.code_assist.text = text,
            Ok(Response::Jumped(index)) => {
                self.remember_code_locations();
                if let Some(capture) = &self.code_assist.capture {
                    self.editor_engine.record_jump(
                        &capture.path,
                        capture.position.line,
                        capture.position.column,
                    );
                }
                self.code_assist.open = false;
                self.editor_buffer_index = index;
                self.refresh_editor_projection();
                self.enter_code_edit_normal();
                self.status = "Source opened · Code locations reopens the result list".into();
            }
            Ok(Response::Details(item)) => {
                if let Some(index) = self
                    .code_assist
                    .indices()
                    .get(self.code_assist.selection)
                    .copied()
                {
                    let row = &mut self.code_assist.rows[index];
                    row.detail = format!(
                        "{}\n\n{}",
                        item["detail"].as_str().unwrap_or_default(),
                        documentation(&item["documentation"])
                    );
                    row.item = item;
                }
            }
            Ok(Response::Applied(snippet)) => {
                self.code_assist.open = false;
                self.code_assist.snippet = snippet;
                self.editor_engine.mode = super::editor::EditorMode::Insert;
                self.refresh_editor_projection();
                self.status =
                    "Completion applied · Tab visits snippet fields · save to write".into();
            }
            Err(e) => self.code_assist.notice = Some(e),
        }
        true
    }
    pub(super) fn sync_linked_snippet(&mut self) -> bool {
        let Some(mut snippet) = self.code_assist.snippet.take() else {
            return false;
        };
        if snippet.path != self.focused_editor_path {
            return false;
        }
        let result = self
            .workspace
            .try_lock()
            .map_err(|e| e.to_string())
            .and_then(|mut ws| {
                let content = ws
                    .project()
                    .buffer_or_file_content(&snippet.path)
                    .map_err(|e| e.to_string())?;
                if content == snippet.text {
                    return Ok(false);
                }
                let old = snippet.ranges[snippet.index].clone();
                let prefix = &snippet.text[..old.start];
                let suffix = &snippet.text[old.end..];
                if !content.starts_with(prefix)
                    || !content.ends_with(suffix)
                    || content.len() < prefix.len() + suffix.len()
                {
                    return Err(
                        "Snippet ended because text outside its active field changed".into(),
                    );
                }
                let edited_end = content.len() - suffix.len();
                let value = content[old.start..edited_end].to_owned();
                let id = snippet.ids[snippet.index];
                snippet.model.set(id, value)?;
                let expansion = snippet.model.expand()?;
                let new_index = expansion
                    .ids
                    .iter()
                    .position(|field| *field == id)
                    .ok_or("Snippet field was removed")?;
                let tail = &snippet.text[snippet.end..];
                let proposed = format!(
                    "{}{}{}",
                    &snippet.text[..snippet.start],
                    expansion.text,
                    tail
                );
                let buffer = ws
                    .project()
                    .buffer(&snippet.path)
                    .cloned()
                    .ok_or("Snippet buffer closed")?;
                let cursor = crate::development::editor::text_position_offset(
                    &content,
                    crate::development::TextPosition {
                        line: buffer.cursor_line,
                        column: buffer.cursor_column,
                    },
                )
                .unwrap_or(old.start);
                let relative = cursor.saturating_sub(old.start);
                snippet.end = snippet.start + expansion.text.len();
                snippet.ids = expansion.ids;
                snippet.ranges = expansion
                    .ranges
                    .into_iter()
                    .map(|r| r.start + snippet.start..r.end + snippet.start)
                    .collect();
                snippet.index = new_index;
                let range = &snippet.ranges[new_index];
                let offset = range.start + relative.min(range.len());
                let position =
                    crate::development::editor::text_position_at_offset(&proposed, offset)
                        .ok_or("Snippet cursor is invalid")?;
                if proposed != content {
                    ws.project_mut()
                        .edit_buffer(&snippet.path, proposed.clone(), Actor::local())
                        .map_err(|e| e.to_string())?;
                    ws.project_mut()
                        .set_buffer_cursor(&snippet.path, position.line, position.column)
                        .map_err(|e| e.to_string())?;
                }
                snippet.text = proposed;
                Ok(true)
            });
        match result {
            Ok(changed) => {
                self.code_assist.snippet = Some(snippet);
                if changed {
                    self.refresh_editor_projection();
                }
                changed
            }
            Err(e) if e.contains("workspace busy") => {
                self.code_assist.snippet = Some(snippet);
                false
            }
            Err(e) => {
                self.status = e;
                true
            }
        }
    }
    pub(super) fn advance_snippet(&mut self, back: bool) -> bool {
        if self.code_assist.snippet.is_none() {
            return false;
        }
        self.sync_linked_snippet();
        let Some(mut snippet) = self.code_assist.snippet.take() else {
            return true;
        };
        let next = if back {
            snippet.index.saturating_sub(1)
        } else {
            snippet.index + 1
        };
        if next >= snippet.ranges.len() {
            return true;
        }
        let previous = snippet.index;
        snippet.index = next;
        let result = self
            .workspace
            .try_lock()
            .map_err(|e| e.to_string())
            .and_then(|mut ws| select_field(ws.project_mut(), &snippet));
        if let Err(e) = result {
            snippet.index = previous;
            self.status = format!("Snippet field could not be selected: {e} · retry Tab");
        }
        self.code_assist.snippet = Some(snippet);
        self.refresh_editor_projection();
        true
    }
}
pub(super) fn handle_key(
    state: &mut super::state::DevTuiState,
    worker: &super::snapshot::SnapshotWorker,
    code: crossterm::event::KeyCode,
) {
    use crossterm::event::KeyCode;
    let view = &mut state.code_assist;
    if code == KeyCode::Esc {
        view.open = false;
        view.pending = None;
        view.requested = None;
        return;
    }
    if view.pending.is_some() {
        return;
    }
    match code {
        KeyCode::Up => view.selection = view.selection.saturating_sub(1),
        KeyCode::Down => {
            view.selection = (view.selection + 1).min(view.indices().len().saturating_sub(1))
        }
        KeyCode::PageDown => view.scroll = view.scroll.saturating_add(5),
        KeyCode::PageUp => view.scroll = view.scroll.saturating_sub(5),
        KeyCode::Backspace => {
            view.filter.pop();
            view.selection = 0;
        }
        KeyCode::Char(c) if !c.is_control() => {
            if view.filter.len() < 256 {
                view.filter.push(c);
            }
            view.selection = 0;
        }
        KeyCode::Right if matches!(view.kind, Some(Kind::Complete | Kind::Snippets)) => {
            if let Some(row) = view
                .indices()
                .get(view.selection)
                .and_then(|i| view.rows.get(*i))
                && let Some(capture) = view.capture.clone()
            {
                match worker.code_assist(Request::Details(capture, row.item.clone())) {
                    Ok(rx) => view.pending = Some(rx),
                    Err(e) => view.notice = Some(e),
                }
            }
        }
        KeyCode::Enter => {
            if let Some(row) = view
                .indices()
                .get(view.selection)
                .and_then(|i| view.rows.get(*i))
                && let Some(capture) = view.capture.clone()
            {
                match worker.code_assist(
                    if matches!(view.kind, Some(Kind::Complete | Kind::Snippets)) {
                        Request::Apply(capture, row.item.clone())
                    } else {
                        Request::Jump(capture, row.item.clone())
                    },
                ) {
                    Ok(rx) => view.pending = Some(rx),
                    Err(e) => view.notice = Some(e),
                }
            }
        }
        _ => {}
    }
}
fn bounded_area(area: ratatui::layout::Rect, view: &View) -> ratatui::layout::Rect {
    let width = if area.width <= 48 {
        area.width.saturating_sub(2).max(8)
    } else {
        (area.width * 3 / 4).clamp(48, 96).min(area.width)
    };
    let maximum_height = if area.height >= 24 {
        (area.height * 2 / 3).max(8)
    } else {
        area.height.saturating_sub(2).max(4)
    }
    .min(area.height);
    let content = if !view.text.is_empty() {
        view.text.lines().count().min(14) + 1
    } else {
        let indices = view.indices();
        let mut lines = 1 + usize::from(area.width < 72);
        let mut group = None;
        for index in indices.iter().take(5) {
            let row = &view.rows[*index];
            lines += 1 + usize::from(row.group.is_some() && row.group.as_deref() != group);
            group = row.group.as_deref();
        }
        if let Some(row) = indices
            .get(view.selection)
            .and_then(|index| view.rows.get(*index))
            && !row.detail.trim().is_empty()
        {
            lines += 1 + row.detail.lines().count().min(8);
        }
        lines
    } as u16;
    let height = content
        .saturating_add(2)
        .clamp(5, maximum_height.max(5))
        .min(area.height);
    ratatui::layout::Rect {
        x: area.x + area.width.saturating_sub(width) / 2,
        y: area.y + area.height.saturating_sub(height) / 2,
        width,
        height,
    }
}

pub(super) fn render(
    frame: &mut ratatui::Frame<'_>,
    state: &super::state::DevTuiState,
    area: ratatui::layout::Rect,
) {
    use ratatui::{
        style::{Modifier, Style},
        text::Line,
        widgets::{Clear, Paragraph, Wrap},
    };
    let view = &state.code_assist;
    let area = bounded_area(area, view);
    let block = glass_tui::theme::workspace::floating(if !view.text.is_empty() {
        " LANGUAGE · PgUp/PgDn · Esc "
    } else if area.width < 72 {
        " LANGUAGE · Enter apply · Esc "
    } else {
        " LANGUAGE · ↑/↓ select · Enter apply · → details · PgUp/PgDn docs · Esc back "
    });
    let inner = block.inner(area);
    let mut lines = Vec::new();
    if view.pending.is_some() || view.requested.is_some() {
        lines.push(Line::from("Loading language assistance…"));
    }
    if let Some(e) = &view.notice {
        lines.push(Line::from(e.as_str()));
    }
    if !view.text.is_empty() {
        lines.extend(
            view.text
                .lines()
                .skip(view.scroll as usize)
                .map(|s| Line::from(s.to_owned())),
        );
    } else {
        lines.push(Line::from(format!("Filter: {}", view.filter)));
        if area.width < 72 {
            lines.push(Line::from("↑↓ select · → details"));
        }
        let indices = view.indices();
        let selected = indices
            .get(view.selection)
            .and_then(|index| view.rows.get(*index));
        let row_height = 1 + usize::from(selected.is_some_and(|row| row.group.is_some()));
        let available = usize::from(inner.height).saturating_sub(lines.len());
        let documentation = selected
            .filter(|row| !row.detail.trim().is_empty())
            .map_or(0, |row| {
                1 + row
                    .detail
                    .lines()
                    .skip(view.scroll as usize)
                    .take(8)
                    .count()
            })
            .min(available.saturating_sub(row_height));
        let visible = (available.saturating_sub(documentation) / row_height).max(1);
        let start = view.selection.saturating_sub(visible - 1);
        let mut previous_group: Option<&str> = None;
        for (n, index) in indices.iter().enumerate().skip(start).take(visible) {
            let row = &view.rows[*index];
            if row.group.as_deref() != previous_group {
                if let Some(group) = row.group.as_deref() {
                    lines.push(
                        Line::from(format!("▾ {group}")).style(
                            Style::default()
                                .fg(glass_tui::theme::workspace::colors().accent)
                                .add_modifier(Modifier::BOLD),
                        ),
                    );
                }
                previous_group = row.group.as_deref();
            }
            lines.push(
                Line::from(format!(
                    "{} {}",
                    if n == view.selection { "›" } else { " " },
                    row.label
                ))
                .style(if n == view.selection {
                    Style::default().fg(glass_tui::theme::workspace::colors().accent_bright)
                } else {
                    Style::default()
                }),
            );
        }
        if let Some(row) = selected
            && documentation > 0
        {
            lines.push(Line::from("─ Documentation ─"));
            lines.extend(
                row.detail
                    .lines()
                    .skip(view.scroll as usize)
                    .take(documentation.saturating_sub(1))
                    .map(|s| Line::from(s.to_owned())),
            );
        }
        if indices.is_empty() && view.pending.is_none() {
            lines.push(Line::from("No matching language results"));
        }
    }
    frame.render_widget(Clear, area);
    frame.render_widget(
        Paragraph::new(lines)
            .block(block)
            .wrap(Wrap { trim: false }),
        area,
    );
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn snippets_expand_choices_and_order_final_stop() {
        let (text, ranges) = expand_snippet("fn ${1:name}(${2|x,y|}) { $0 }").unwrap();
        assert_eq!(text, "fn name(x) {  }");
        assert_eq!(&text[ranges[0].clone()], "name");
        assert_eq!(&text[ranges[1].clone()], "x");
        assert!(ranges[2].is_empty());
        assert_eq!(expand_snippet("${1:a} $1").unwrap().0, "a a");
        assert!(expand_snippet("${1/regexp/x/}").is_ok());
    }
    #[test]
    fn completions_apply_utf16_edits_and_additional_imports() {
        let c = Capture {
            path: "a.rs".into(),
            server: String::new(),
            content: "😀\nfo".into(),
            disk: "😀\nfo".into(),
            position: TextPosition { line: 2, column: 3 },
        };
        let item = json!({"label":"foo","insertTextFormat":2,"textEdit":{"range":{"start":{"line":1,"character":0},"end":{"line":1,"character":2}},"newText":"foo(${1:x})$0"},"additionalTextEdits":[{"range":{"start":{"line":0,"character":0},"end":{"line":0,"character":0}},"newText":"use x;\n"}]});
        let (text, snippet) = completion_edit(&c, &item).unwrap();
        assert_eq!(text, "use x;\n😀\nfoo(x)");
        assert_eq!(&text[snippet.unwrap().ranges[0].clone()], "x");
    }
}

#[cfg(test)]
mod integration_tests {
    use super::*;
    #[test]
    fn assistance_syncs_unsaved_buffers_and_rejects_changed_completion_base() {
        if std::process::Command::new("python3")
            .arg("--version")
            .output()
            .is_err()
        {
            return;
        }
        let root =
            std::env::temp_dir().join(crate::thread_store::random_id("code-assist").unwrap());
        std::fs::create_dir(&root).unwrap();
        std::fs::write(root.join("a.rs"), "fo").unwrap();
        let mut ws = crate::workspace::DevelopmentWorkspace::open(&root).unwrap();
        ws.project_mut()
            .open_buffer("a.rs", Actor::local())
            .unwrap();
        ws.project_mut().set_buffer_cursor("a.rs", 1, 3).unwrap();
        ws.language()
            .start(
                "fixture",
                &crate::lsp::LanguageServerConfig {
                    command: "python3".into(),
                    arguments: vec![format!(
                        "{}/tests/fixtures/fake_lsp_assist.py",
                        env!("CARGO_MANIFEST_DIR")
                    )],
                },
            )
            .unwrap();
        let capture = Capture {
            path: "a.rs".into(),
            server: String::new(),
            content: "fo".into(),
            disk: "fo".into(),
            position: TextPosition { line: 1, column: 3 },
        };
        let Response::Items(base, items) =
            execute(&mut ws, Request::Query(Kind::Complete, capture)).unwrap()
        else {
            panic!("completion list")
        };
        assert_eq!(items.len(), 2);
        assert!(items[1].detail.contains("Call foo"));
        ws.project_mut()
            .edit_buffer("a.rs", "changed".into(), Actor::local())
            .unwrap();
        assert!(execute(&mut ws, Request::Apply(base.clone(), items[1].item.clone())).is_err());
        ws.project_mut()
            .edit_buffer("a.rs", "fo".into(), Actor::local())
            .unwrap();
        let Response::Applied(Some(snippet)) =
            execute(&mut ws, Request::Apply(base, items[1].item.clone())).unwrap()
        else {
            panic!("snippet")
        };
        assert_eq!(snippet.text, "foo(value)");
        assert_eq!(
            ws.project()
                .selected_editor_text("a.rs")
                .unwrap()
                .as_deref(),
            Some("value")
        );
        assert_eq!(std::fs::read_to_string(root.join("a.rs")).unwrap(), "fo");
        std::fs::remove_dir_all(root).unwrap();
    }
}
