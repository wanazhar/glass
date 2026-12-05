//! Coverage inspection and source annotations share the imported source snapshot.
use super::state::DevTuiState;
use crossterm::event::{KeyCode, KeyModifiers};
use std::sync::{
    Arc,
    mpsc::{Receiver, TryRecvError},
};
pub(super) enum Request {
    Import(String),
    Jump(String, String, u32),
}
pub(super) enum Response {
    Imported(Arc<crate::coverage::Report>),
    Jumped(usize),
}
pub(super) fn execute(
    ws: &mut crate::workspace::DevelopmentWorkspace,
    request: Request,
) -> Result<Response, String> {
    match request {
        Request::Import(path) => crate::coverage::import(ws.project().root(), &path)
            .map(|r| Response::Imported(Arc::new(r))),
        Request::Jump(path, source, line) => {
            let p = ws.project_mut();
            if p.buffer_or_file_content(&path).map_err(|e| e.to_string())? != source {
                return Err(
                    "Coverage source changed; rerun tests and import coverage again".into(),
                );
            }
            p.open_buffer(&path, crate::development::Actor::local())
                .map_err(|e| e.to_string())?;
            p.set_buffer_cursor(&path, line, 1)
                .map_err(|e| e.to_string())?;
            Ok(Response::Jumped(
                p.buffers().position(|b| b.path == path).unwrap_or_default(),
            ))
        }
    }
}
#[derive(Default)]
pub(super) struct View {
    pub open: bool,
    pub report: Option<Arc<crate::coverage::Report>>,
    pub enabled: bool,
    pub request: bool,
    pending: Option<Receiver<Result<Response, String>>>,
    input: Option<String>,
    selection: usize,
    notice: String,
}
impl DevTuiState {
    pub(super) fn open_coverage(&mut self) {
        self.coverage.open = true;
        if self.coverage.report.is_none() {
            self.coverage.input = Some("coverage/lcov.info".into());
        }
    }
    pub(super) fn poll_coverage(&mut self, _worker: &super::snapshot::SnapshotWorker) -> bool {
        if self.coverage.request {
            self.coverage.request = false;
            self.open_coverage();
            return true;
        }
        let v = &mut self.coverage;
        if let Some(rx) = &v.pending {
            let response = match rx.try_recv() {
                Ok(r) => r,
                Err(TryRecvError::Empty) => return false,
                Err(_) => Err("Coverage worker stopped".into()),
            };
            v.pending = None;
            match response {
                Ok(Response::Imported(report)) => {
                    v.report = Some(report);
                    v.input = None;
                    v.enabled = true;
                    v.notice =
                        "Coverage imported · rerun tests and reimport after source edits".into();
                }
                Ok(Response::Jumped(index)) => {
                    v.open = false;
                    self.test_explorer.open = false;
                    self.editor_buffer_index = index;
                    self.refresh_editor_projection();
                    self.enter_code_edit_normal();
                }
                Err(e) => v.notice = e,
            }
            return true;
        }
        false
    }
    pub(super) fn coverage_notes(&self) -> Vec<(u32, String)> {
        if !self.coverage.enabled {
            return Vec::new();
        }
        self.coverage
            .report
            .as_ref()
            .and_then(|r| r.files.get(&self.focused_editor_path))
            .filter(|f| f.source == self.focused_editor_content)
            .map(|f| {
                f.lines
                    .iter()
                    .filter(|(_, hits)| **hits == 0)
                    .map(|(line, _)| (*line, "uncovered".into()))
                    .collect()
            })
            .unwrap_or_default()
    }
}
pub(super) fn key(
    state: &mut DevTuiState,
    worker: &super::snapshot::SnapshotWorker,
    code: KeyCode,
    modifiers: KeyModifiers,
) {
    let v = &mut state.coverage;
    if v.pending.is_some() {
        return;
    }
    let mut request = None;
    if let Some(input) = &mut v.input {
        match code {
            KeyCode::Esc => {
                v.input = None;
                if v.report.is_none() {
                    v.open = false;
                }
            }
            KeyCode::Enter => request = Some(Request::Import(input.clone())),
            KeyCode::Char('u') if modifiers.contains(KeyModifiers::CONTROL) => input.clear(),
            KeyCode::Backspace => {
                input.pop();
            }
            KeyCode::Char(c) if !c.is_control() && input.len() + c.len_utf8() <= 4096 => {
                input.push(c)
            }
            _ => {}
        }
    } else {
        match code {
            KeyCode::Esc => v.open = false,
            KeyCode::Char('i') => {
                v.input = Some(
                    v.report
                        .as_ref()
                        .map_or("coverage/lcov.info".into(), |r| r.path.clone()),
                )
            }
            KeyCode::Char('r') => {
                if let Some(r) = &v.report {
                    request = Some(Request::Import(r.path.clone()));
                }
            }
            KeyCode::Char('v') => v.enabled = !v.enabled,
            KeyCode::Up | KeyCode::Char('k') => v.selection = v.selection.saturating_sub(1),
            KeyCode::Down | KeyCode::Char('j') => {
                v.selection = (v.selection + 1).min(
                    v.report
                        .as_ref()
                        .map_or(0, |r| r.files.len().saturating_sub(1)),
                )
            }
            KeyCode::Enter => {
                if let Some((path, file)) = v
                    .report
                    .as_ref()
                    .and_then(|r| ordered_files(r).into_iter().nth(v.selection))
                {
                    let line = file
                        .lines
                        .iter()
                        .find(|(_, hits)| **hits == 0)
                        .map_or(1, |(line, _)| *line);
                    request = Some(Request::Jump(path.clone(), file.source.clone(), line));
                }
            }
            _ => {}
        }
    }
    if let Some(request) = request {
        match worker.coverage(request) {
            Ok(rx) => v.pending = Some(rx),
            Err(e) => v.notice = e,
        }
    }
}
pub(super) fn paste(state: &mut DevTuiState, text: &str) {
    if let Some(input) = &mut state.coverage.input
        && input.len() + text.len() <= 4096
        && !text.chars().any(char::is_control)
    {
        input.push_str(text);
    }
}
fn uncovered(file: &crate::coverage::File) -> usize {
    file.lines.values().filter(|hits| **hits == 0).count()
}
fn ordered_files<'a>(
    report: &'a crate::coverage::Report,
) -> Vec<(&'a String, &'a crate::coverage::File)> {
    let mut rows: Vec<_> = report.files.iter().collect();
    rows.sort_by(|(path_a, a), (path_b, b)| {
        uncovered(b)
            .cmp(&uncovered(a))
            .then_with(|| path_a.cmp(path_b))
    });
    rows
}
fn aggregate(report: &crate::coverage::Report) -> String {
    let total: usize = report.files.values().map(|f| f.lines.len()).sum();
    let hit: usize = report
        .files
        .values()
        .map(|f| f.lines.values().filter(|hits| **hits > 0).count())
        .sum();
    let uncovered = total.saturating_sub(hit);
    format!(
        "TOTAL {hit}/{total} lines ({:.1}%) · {uncovered} uncovered",
        100.0 * hit as f64 / total.max(1) as f64
    )
}
fn gap_bar(file: &crate::coverage::File) -> String {
    let uncovered = uncovered(file);
    let total = file.lines.len().max(1);
    let filled = (uncovered * 8 + total - 1) / total;
    format!(
        "gap {uncovered} {}{}",
        "█".repeat(filled.min(8)),
        "░".repeat(8usize.saturating_sub(filled))
    )
}
fn freshness(file: &crate::coverage::File, current: Option<&str>) -> &'static str {
    match current {
        Some(current) if current == file.source => "current",
        Some(_) => "STALE — reimport",
        None => "source unavailable",
    }
}
pub(super) fn render(
    frame: &mut ratatui::Frame<'_>,
    state: &DevTuiState,
    area: ratatui::layout::Rect,
) {
    let v = &state.coverage;
    let mut body = Vec::new();
    let mut focus = None;
    if let Some(input) = &v.input {
        body.push("Import LCOV or Cobertura XML from a project path".into());
        body.push(format!("Path: {input}"));
    } else if let Some(report) = &v.report {
        body.push(format!(
            "{} · annotations {}",
            report.path,
            if v.enabled { "visible" } else { "hidden" }
        ));
        body.push(aggregate(report));
        let workspace = state.ws().ok();
        let rows = ordered_files(report);
        let visible = usize::from(area.height.saturating_sub(9)).max(1);
        for (i, (path, file)) in rows
            .iter()
            .enumerate()
            .skip(v.selection.saturating_sub(visible - 1))
            .take(visible)
        {
            if i == v.selection {
                focus = Some(body.len());
            }
            let current = workspace
                .as_ref()
                .and_then(|workspace| workspace.project().buffer_or_file_content(path).ok());
            body.push(format!(
                "{} {path} · {} · {} · {}",
                if i == v.selection { "›" } else { " " },
                file.summary(),
                gap_bar(file),
                freshness(file, current.as_deref())
            ));
        }
    }
    let draw = if focus.is_some() {
        super::repository_manager::draw_focused
    } else {
        super::repository_manager::draw
    };
    draw(
        frame,
        area,
        " TEST COVERAGE ",
        body,
        vec![
            v.notice.clone(),
            if v.pending.is_some() {
                "Importing coverage…".into()
            } else if v.input.is_some() {
                "Enter import · Ctrl-U clear · Esc cancel".into()
            } else {
                "Enter first uncovered line · i import · r reload · v annotations · Esc".into()
            },
        ],
        focus.unwrap_or(0),
    );
}
pub(super) fn highlight(state: &DevTuiState, text: &mut ratatui::text::Text<'static>) {
    if !state.coverage.enabled {
        return;
    }
    let Some(file) = state
        .coverage
        .report
        .as_ref()
        .and_then(|r| r.files.get(&state.focused_editor_path))
        .filter(|f| f.source == state.focused_editor_content)
    else {
        return;
    };
    let mut line = 0u32;
    for row in &mut text.lines {
        let prefix = row
            .spans
            .iter()
            .take(16)
            .map(|s| s.content.as_ref())
            .collect::<String>();
        if let Some((gutter, _)) = prefix.split_once('│')
            && let Some(n) = gutter.split_whitespace().next_back().and_then(|s| {
                s.trim_start_matches(|c: char| !c.is_ascii_digit())
                    .parse::<u32>()
                    .ok()
            })
        {
            line = n;
        }
        if file.lines.get(&line) == Some(&0)
            && let Some(gutter) = row.spans.first_mut()
        {
            // Coverage is a gutter annotation. Keep syntax, selections,
            // and the active source line readable underneath it.
            gutter.style = gutter
                .style
                .fg(glass_tui::theme::workspace::colors().warning);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::BTreeMap;

    fn file(lines: &[(u32, u64)]) -> crate::coverage::File {
        crate::coverage::File {
            source: "source".into(),
            lines: lines.iter().copied().collect(),
        }
    }

    #[test]
    fn coverage_overview_orders_largest_uncovered_gaps_first() {
        let mut files = BTreeMap::new();
        files.insert("small.py".into(), file(&[(1, 1), (2, 0)]));
        files.insert("large.py".into(), file(&[(1, 0), (2, 0), (3, 0), (4, 1)]));
        let report = crate::coverage::Report {
            files,
            path: "coverage/lcov.info".into(),
        };
        assert_eq!(ordered_files(&report)[0].0, "large.py");
        assert!(aggregate(&report).contains("TOTAL 2/6 lines (33.3%)"));
        assert!(gap_bar(&report.files["large.py"]).contains("gap 3"));
        assert_eq!(
            freshness(&report.files["large.py"], Some("source")),
            "current"
        );
        assert_eq!(
            freshness(&report.files["large.py"], Some("edited")),
            "STALE — reimport"
        );
    }
}
