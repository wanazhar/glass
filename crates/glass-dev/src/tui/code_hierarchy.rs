//! Lazy, bounded LSP call/type trees with content-pinned source navigation.
use super::code_assist::Capture;
use serde_json::{Value, json};
use std::{
    sync::{
        Arc,
        mpsc::{Receiver, TryRecvError},
    },
    time::Duration,
};
#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Family {
    Calls,
    Types,
}
impl Family {
    fn prepare(self) -> &'static str {
        match self {
            Self::Calls => "textDocument/prepareCallHierarchy",
            Self::Types => "textDocument/prepareTypeHierarchy",
        }
    }
    fn method(self, reverse: bool) -> &'static str {
        match (self, reverse) {
            (Self::Calls, false) => "callHierarchy/incomingCalls",
            (Self::Calls, true) => "callHierarchy/outgoingCalls",
            (Self::Types, false) => "typeHierarchy/supertypes",
            (Self::Types, true) => "typeHierarchy/subtypes",
        }
    }
    fn label(self, reverse: bool) -> &'static str {
        match (self, reverse) {
            (Self::Calls, false) => "Incoming callers",
            (Self::Calls, true) => "Outgoing calls",
            (Self::Types, false) => "Supertypes",
            (Self::Types, true) => "Subtypes",
        }
    }
}
#[derive(Clone)]
pub(super) struct Node {
    pub label: String,
    item: Value,
    target: Value,
    parent: Option<usize>,
    expanded: bool,
    loaded: bool,
    pub detail: String,
}
impl Node {
    fn identity(&self) -> String {
        format!("{}:{}", self.item["uri"], self.item["selectionRange"])
    }
}
pub(super) enum Request {
    Prepare(Capture, Family),
    Expand(Arc<Capture>, Family, bool, Node),
    Jump(Arc<Capture>, Value),
}
pub(super) enum Response {
    Roots(Arc<Capture>, Vec<Node>),
    Children(Vec<Node>),
    Jumped(usize),
}
#[derive(Default)]
pub(super) struct View {
    pub open: bool,
    pub requested: Option<Family>,
    pending: Option<Receiver<Result<Response, String>>>,
    capture: Option<Arc<Capture>>,
    family: Option<Family>,
    reverse: bool,
    nodes: Vec<Node>,
    selection: usize,
    expanding: Option<usize>,
    notice: Option<String>,
}
fn nodes(
    project: &crate::development::ProjectWorkspace,
    value: &Value,
    family: Family,
    reverse: bool,
    root: bool,
) -> Vec<Node> {
    value
        .as_array()
        .into_iter()
        .flatten()
        .take(256)
        .filter_map(|entry| {
            let item = if root || family == Family::Types {
                entry
            } else {
                &entry[if reverse { "to" } else { "from" }]
            };
            let location = json!({"uri":item["uri"],"range":item["selectionRange"]});
            let candidate = super::code_locations::rows(project, &location)
                .into_iter()
                .next()?;
            let name = item["name"]
                .as_str()
                .unwrap_or("symbol")
                .chars()
                .filter(|c| !c.is_control())
                .take(240)
                .collect::<String>();
            Some(Node {
                label: format!("{name} · {}", candidate.label),
                target: candidate.item,
                item: item.clone(),
                parent: None,
                expanded: false,
                loaded: false,
                detail: format!(
                    "{}\n{}",
                    super::code_assist::documentation(&item["detail"]),
                    candidate.detail
                ),
            })
        })
        .collect()
}
fn validate(ws: &crate::workspace::DevelopmentWorkspace, capture: &Capture) -> Result<(), String> {
    let p = ws.project();
    if p.buffer_or_file_content(&capture.path)
        .map_err(|e| e.to_string())?
        != capture.content
        || p.read_file_snapshot(&capture.path)
            .map_err(|e| e.to_string())?
            != capture.disk
    {
        return Err("Hierarchy source changed. Reopen the hierarchy at the current cursor.".into());
    }
    Ok(())
}
pub(super) fn execute(
    ws: &mut crate::workspace::DevelopmentWorkspace,
    request: Request,
) -> Result<Response, String> {
    match request {
        Request::Prepare(mut capture, family) => {
            validate(ws, &capture)?;
            let name = crate::language_routes::resolve(ws, &capture.path)?;
            let documents = crate::language_routes::documents(ws, &name);
            if documents.len() > 128
                || documents.iter().map(|b| b.1.len()).sum::<usize>() > 16 * 1024 * 1024
            {
                return Err("Language context exceeds workspace limits".into());
            }
            capture.server = name.clone();
            let client = ws.language().client_mut(&name).map_err(|e| e.to_string())?;
            client
                .require_hierarchy(family == Family::Calls)
                .map_err(|e| e.to_string())?;
            for (path, content) in documents {
                client
                    .sync_document_with_content(&path, &content)
                    .map_err(|e| e.to_string())?;
            }
            let uri = client
                .sync_document_with_content(&capture.path, &capture.content)
                .map_err(|e| e.to_string())?
                .uri;
            let offset = crate::development::editor::text_position_offset(
                &capture.content,
                capture.position,
            )
            .ok_or("Invalid source position")?;
            let before = &capture.content[..offset];
            let line = before.bytes().filter(|b| *b == b'\n').count();
            let character = before
                .rsplit('\n')
                .next()
                .unwrap_or_default()
                .encode_utf16()
                .count();
            let value=client.raw_request(family.prepare(),json!({"textDocument":{"uri":uri},"position":{"line":line,"character":character}}),Duration::from_secs(15)).map_err(|e|e.to_string())?.result;
            Ok(Response::Roots(
                Arc::new(capture),
                nodes(ws.project(), &value, family, false, true),
            ))
        }
        Request::Expand(capture, family, reverse, node) => {
            validate(ws, &capture)?;
            let current = super::code_locations::rows(
                ws.project(),
                &json!({"uri":node.item["uri"],"range":node.item["selectionRange"]}),
            );
            if current.first().is_none_or(|r| r.item != node.target) {
                return Err("Hierarchy target changed. Reopen the hierarchy.".into());
            }
            let client = ws
                .language()
                .client_mut(&capture.server)
                .map_err(|e| e.to_string())?;
            let value = client
                .raw_request(
                    family.method(reverse),
                    json!({"item":node.item}),
                    Duration::from_secs(15),
                )
                .map_err(|e| e.to_string())?
                .result;
            Ok(Response::Children(nodes(
                ws.project(),
                &value,
                family,
                reverse,
                false,
            )))
        }
        Request::Jump(capture, item) => {
            super::code_locations::jump(ws.project_mut(), &capture, &item).map(Response::Jumped)
        }
    }
}
impl View {
    fn depth(&self, mut index: usize) -> usize {
        let mut depth = 0;
        while let Some(parent) = self.nodes[index].parent {
            depth += 1;
            index = parent;
            if depth >= 16 {
                break;
            }
        }
        depth
    }
    fn visible(&self) -> Vec<usize> {
        fn append(nodes: &[Node], parent: Option<usize>, out: &mut Vec<usize>) {
            for (i, n) in nodes.iter().enumerate().filter(|(_, n)| n.parent == parent) {
                out.push(i);
                if n.expanded {
                    append(nodes, Some(i), out);
                }
            }
        }
        let mut rows = Vec::new();
        append(&self.nodes, None, &mut rows);
        rows
    }
    fn insert(&mut self, parent: usize, children: Vec<Node>) {
        let mut ancestors = std::collections::BTreeSet::new();
        let mut at = Some(parent);
        while let Some(i) = at {
            ancestors.insert(self.nodes[i].identity());
            at = self.nodes[i].parent;
        }
        let mut seen = std::collections::BTreeSet::new();
        let mut recursive = 0;
        for mut node in children {
            if self.nodes.len() >= 512 {
                self.notice = Some(
                    "Hierarchy capped at 512 nodes; reopen from a child symbol to explore further"
                        .into(),
                );
                break;
            }
            if ancestors.contains(&node.identity()) {
                recursive += 1;
                continue;
            }
            if !seen.insert(node.identity()) {
                continue;
            }
            node.parent = Some(parent);
            self.nodes.push(node);
        }
        self.nodes[parent].expanded = true;
        self.nodes[parent].loaded = true;
        if recursive > 0 {
            self.notice = Some(format!("{recursive} recursive edges omitted"));
        }
    }
}
impl super::state::DevTuiState {
    pub(super) fn open_code_hierarchy(&mut self, family: Option<Family>) {
        self.code_hierarchy.open = true;
        if let Some(family) = family {
            self.code_hierarchy.requested = Some(family);
            self.code_hierarchy.family = Some(family);
            self.code_hierarchy.nodes.clear();
            self.code_hierarchy.notice = None;
            self.code_hierarchy.reverse = false;
            self.code_hierarchy.selection = 0;
        } else if self.code_hierarchy.capture.is_none() {
            self.code_hierarchy.notice = Some("No hierarchy results yet".into());
        }
    }
    fn queue_hierarchy(&mut self, worker: &super::snapshot::SnapshotWorker, request: Request) {
        match worker.code_hierarchy(request) {
            Ok(rx) => self.code_hierarchy.pending = Some(rx),
            Err(e) => self.code_hierarchy.notice = Some(e),
        }
    }
    pub(super) fn poll_code_hierarchy(&mut self, worker: &super::snapshot::SnapshotWorker) -> bool {
        if self.editor_input_pending() {
            return false;
        }
        if let Some(family) = self.code_hierarchy.requested {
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
                        position: crate::development::TextPosition {
                            line: self.focused_editor_line,
                            column: self.focused_editor_column,
                        },
                    })
                });
            if capture
                .as_ref()
                .is_err_and(|e| e.contains("workspace busy"))
            {
                return false;
            }
            self.code_hierarchy.requested = None;
            match capture {
                Ok(c) => self.queue_hierarchy(worker, Request::Prepare(c, family)),
                Err(e) => self.code_hierarchy.notice = Some(e),
            }
            return true;
        }
        let v = &mut self.code_hierarchy;
        let Some(rx) = &v.pending else {
            return false;
        };
        let result = match rx.try_recv() {
            Ok(r) => r,
            Err(TryRecvError::Empty) => return false,
            Err(_) => Err("Hierarchy worker stopped".into()),
        };
        v.pending = None;
        match result {
            Ok(Response::Roots(c, nodes)) => {
                v.capture = Some(c);
                v.nodes = nodes;
                v.selection = 0;
            }
            Ok(Response::Children(nodes)) => {
                if let Some(parent) = v.expanding.take() {
                    v.insert(parent, nodes);
                }
            }
            Ok(Response::Jumped(index)) => {
                v.open = false;
                self.editor_buffer_index = index;
                self.refresh_editor_projection();
                self.enter_code_edit_normal();
            }
            Err(e) => v.notice = Some(e),
        }
        true
    }
}
pub(super) fn handle_key(
    state: &mut super::state::DevTuiState,
    worker: &super::snapshot::SnapshotWorker,
    code: crossterm::event::KeyCode,
) {
    use crossterm::event::KeyCode;
    let v = &mut state.code_hierarchy;
    if v.pending.is_some() {
        return;
    }
    let visible = v.visible();
    let selected = visible.get(v.selection).copied();
    match code {
        KeyCode::Esc => v.open = false,
        KeyCode::Up | KeyCode::Char('k') => v.selection = v.selection.saturating_sub(1),
        KeyCode::Down | KeyCode::Char('j') => {
            v.selection = (v.selection + 1).min(visible.len().saturating_sub(1))
        }
        KeyCode::Tab => {
            v.reverse = !v.reverse;
            v.nodes.retain(|n| n.parent.is_none());
            for n in &mut v.nodes {
                n.loaded = false;
                n.expanded = false;
            }
            v.selection = 0;
            v.notice = None;
        }
        KeyCode::Right | KeyCode::Char('l' | ' ') => {
            if let Some(index) = selected {
                if v.depth(index) >= 16 {
                    v.notice = Some(
                        "Hierarchy depth capped at 16; jump to the symbol and reopen it".into(),
                    );
                    return;
                }
                if v.nodes[index].loaded {
                    v.nodes[index].expanded = !v.nodes[index].expanded;
                } else if let (Some(capture), Some(family)) = (v.capture.clone(), v.family) {
                    let request =
                        Request::Expand(capture, family, v.reverse, v.nodes[index].clone());
                    v.expanding = Some(index);
                    state.queue_hierarchy(worker, request);
                }
            }
        }
        KeyCode::Left | KeyCode::Char('h') => {
            if let Some(index) = selected {
                if v.nodes[index].expanded {
                    v.nodes[index].expanded = false;
                } else if let Some(parent) = v.nodes[index].parent {
                    v.selection = visible.iter().position(|i| *i == parent).unwrap_or(0);
                }
            }
        }
        KeyCode::Enter => {
            if let (Some(index), Some(capture)) = (selected, v.capture.clone()) {
                let request = Request::Jump(capture, v.nodes[index].target.clone());
                state.queue_hierarchy(worker, request);
            }
        }
        _ => {}
    }
}
fn symbol_name(label: &str) -> &str {
    label.split(" · ").next().unwrap_or(label)
}
fn ancestry(view: &View, index: usize) -> String {
    let mut chain = vec![index];
    let mut at = view.nodes[index].parent;
    while let Some(parent) = at {
        chain.push(parent);
        at = view.nodes[parent].parent;
        if chain.len() >= 16 {
            break;
        }
    }
    chain.reverse();
    chain
        .into_iter()
        .map(|i| symbol_name(&view.nodes[i].label))
        .collect::<Vec<_>>()
        .join(" › ")
}
pub(super) fn render(
    frame: &mut ratatui::Frame<'_>,
    state: &super::state::DevTuiState,
    area: ratatui::layout::Rect,
) {
    let v = &state.code_hierarchy;
    let mut body = vec![
        v.family
            .map_or("Code hierarchy", |f| f.label(v.reverse))
            .into(),
    ];
    let visible = v.visible();
    let available = usize::from(area.height).saturating_sub(13).max(1);
    let start = v.selection.saturating_sub(available - 1);
    for (row, index) in visible.iter().enumerate().skip(start).take(available) {
        let n = &v.nodes[*index];
        body.push(format!(
            "{} {}{} {}",
            if row == v.selection { "›" } else { " " },
            if v.depth(*index) == 0 {
                String::new()
            } else {
                format!("{}·", v.depth(*index))
            },
            if n.expanded {
                "▾"
            } else if n.loaded {
                "·"
            } else {
                "▸"
            },
            n.label
        ));
    }
    if visible.is_empty() {
        body.push("No hierarchy symbols in this project".into());
    }
    if let Some(index) = visible.get(v.selection).copied() {
        body.push(format!("DEPTH {} · {}", v.depth(index), ancestry(v, index)));
        body.extend(v.nodes[index].detail.lines().take(5).map(str::to_owned));
    }
    let mut footer=vec!["j/k select · Right/Space expand · Left collapse/parent · Enter source · Tab direction · Esc".into()];
    if v.pending.is_some() {
        footer.insert(0, "Loading hierarchy…".into());
    }
    if let Some(e) = &v.notice {
        footer.insert(0, e.clone());
    }
    super::repository_manager::draw(frame, area, " CODE HIERARCHY ", body, footer, 0);
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn hierarchy_keeps_duplicate_edges_out_and_collapses_descendants() {
        let node = |n: &str| Node {
            label: n.into(),
            item: json!({"uri":n,"selectionRange":{}}),
            target: Value::Null,
            parent: None,
            expanded: false,
            loaded: false,
            detail: String::new(),
        };
        let mut v = View {
            nodes: vec![node("root")],
            ..View::default()
        };
        v.insert(0, vec![node("root"), node("child"), node("child")]);
        assert_eq!(v.nodes.len(), 2);
        assert_eq!(v.visible(), vec![0, 1]);
        v.insert(1, vec![node("root"), node("leaf")]);
        assert_eq!(v.visible(), vec![0, 1, 2]);
        v.nodes[0].expanded = false;
        assert_eq!(v.visible(), vec![0]);
    }
}

#[cfg(test)]
mod narrow_identity_tests {
    use super::*;

    fn node(name: &str, parent: Option<usize>) -> Node {
        Node {
            label: format!("{name} · src/lib.rs:1 · snippet"),
            item: json!({"uri":name,"selectionRange":{}}),
            target: Value::Null,
            parent,
            expanded: true,
            loaded: true,
            detail: String::new(),
        }
    }

    #[test]
    fn depth_eight_keeps_symbol_and_ancestry_identifiable() {
        let mut nodes = vec![node("root", None)];
        for depth in 1..=8 {
            let name = format!("level{depth}");
            nodes.push(node(&name, Some(depth - 1)));
        }
        let view = View {
            nodes,
            selection: 8,
            ..View::default()
        };
        assert_eq!(view.depth(8), 8);
        assert_eq!(symbol_name(&view.nodes[8].label), "level8");
        let ancestry = ancestry(&view, 8);
        assert!(ancestry.contains("root"), "{ancestry}");
        assert!(ancestry.ends_with("level8"), "{ancestry}");
    }
}
