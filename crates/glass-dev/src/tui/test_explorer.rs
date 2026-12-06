//! Test cases form a navigable tree; discovery runs without the workspace mutex.
use crate::testing::{
    TestRunState, TestSuite,
    explorer::{Case, Catalog},
};
use crossterm::event::{KeyCode, KeyModifiers};
use std::{
    collections::{BTreeMap, BTreeSet, VecDeque},
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
        mpsc::{Receiver, TryRecvError},
    },
    time::{Duration, Instant},
};
#[derive(Clone)]
pub(super) struct Run {
    id: String,
    suite: String,
    filter: Option<String>,
    state: TestRunState,
}
pub(super) enum Request {
    Snapshot,
    Run(TestSuite, Option<Case>),
    Cancel(String),
    Output(String),
    Jump(Case),
}
pub(super) enum Response {
    Snapshot(Vec<TestSuite>, Vec<String>, Vec<Run>),
    Started(Run),
    Cancelled,
    Output(String),
    Jump(usize),
}
pub(super) fn execute(
    ws: &mut crate::workspace::DevelopmentWorkspace,
    request: Request,
) -> Result<Response, String> {
    match request {
        Request::Snapshot => {
            let suites = ws.tests().suites().cloned().collect();
            let paths = ws
                .project()
                .list_files()
                .map_err(|e| e.to_string())?
                .into_iter()
                .filter(|e| matches!(e.kind, crate::development::FileKind::File))
                .take(512)
                .map(|e| e.path)
                .collect();
            let runs = ws
                .tests()
                .results()
                .chain(ws.tests().running())
                .map(|r| Run {
                    id: r.id.clone(),
                    suite: r.suite_id.clone(),
                    filter: r.test_filter.clone(),
                    state: r.state,
                })
                .collect();
            Ok(Response::Snapshot(suites, paths, runs))
        }
        Request::Run(suite, case) => {
            if !ws.tests().suites().any(|s| s == &suite) {
                return Err("Test suite configuration changed; reopen the explorer".into());
            }
            if ws.project().buffers().any(|b| b.dirty) {
                return Err("Save open Code buffers before running tests".into());
            }
            let id = crate::thread_store::random_id("explorer-test").map_err(|e| e.to_string())?;
            let revision = ws.project().revision();
            let run = if let Some(case) = case {
                ws.tests_mut()
                    .start_explorer(&id, &suite.id, revision, &case)
            } else {
                ws.tests_mut()
                    .start(&id, &suite.id, "local", revision, None)
            }
            .map_err(|e| e.to_string())?;
            Ok(Response::Started(Run {
                id: run.id,
                suite: run.suite_id,
                filter: run.test_filter,
                state: run.state,
            }))
        }
        Request::Cancel(id) => {
            ws.tests_mut().cancel(&id).map_err(|e| e.to_string())?;
            Ok(Response::Cancelled)
        }
        Request::Output(id) => Ok(Response::Output(
            ws.tests()
                .results()
                .chain(ws.tests().running())
                .find(|r| r.id == id)
                .map(|r| {
                    if r.state == TestRunState::Running {
                        "Run in progress; output is available when it completes".into()
                    } else {
                        r.output.clone()
                    }
                })
                .ok_or("Run output unavailable")?,
        )),
        Request::Jump(case) => {
            if case.line == 0 {
                return Err("This case has no unambiguous source location".into());
            }
            let path = case
                .path
                .as_deref()
                .ok_or("This collected case has no unambiguous source location")?;
            let disk = ws
                .project()
                .read_file_snapshot(path)
                .map_err(|e| e.to_string())?;
            if case
                .hash
                .as_ref()
                .is_some_and(|h| *h != crate::git::diff_fingerprint(&disk))
            {
                return Err("Test source changed; collect the suite again".into());
            }
            let p = ws.project_mut();
            let b = p
                .open_buffer(path, crate::development::Actor::local())
                .map_err(|e| e.to_string())?;
            p.set_buffer_cursor(
                path,
                case.line.min(b.content.split('\n').count() as u32).max(1),
                1,
            )
            .map_err(|e| e.to_string())?;
            Ok(Response::Jump(
                p.buffers().position(|b| b.path == path).unwrap_or_default(),
            ))
        }
    }
}
#[derive(Clone)]
enum Row {
    Suite(String),
    File(String, String),
    Case(String, usize),
}
#[derive(Default)]
pub(super) struct View {
    pub open: bool,
    pub requested: bool,
    pending: Option<Receiver<Result<Response, String>>>,
    suites: Vec<TestSuite>,
    paths: Vec<String>,
    catalogs: BTreeMap<String, Catalog>,
    expanded: BTreeSet<String>,
    runs: Vec<Run>,
    selection: usize,
    filter: String,
    filtering: bool,
    snapshot_pending: bool,
    notice: Option<String>,
    output: Option<String>,
    scroll: usize,
    failed_only: bool,
    collector: Option<Receiver<Result<(String, Catalog), String>>>,
    cancel: Option<Arc<AtomicBool>>,
    queue: VecDeque<(TestSuite, Case)>,
    running: Option<String>,
    last: Option<Instant>,
}
impl Drop for View {
    fn drop(&mut self) {
        if let Some(cancel) = &self.cancel {
            cancel.store(true, Ordering::Release);
        }
    }
}
impl View {
    fn state(&self, suite: &str, filter: &str) -> Option<TestRunState> {
        self.runs
            .iter()
            .rev()
            .find(|r| r.suite == suite && r.filter.as_deref() == Some(filter))
            .map(|r| r.state)
    }
    fn outcome_summary(&self) -> String {
        let mut passed = 0;
        let mut failed = 0;
        let mut running = 0;
        let mut cancelled = 0;
        let mut remaining = 0;
        for (suite, catalog) in &self.catalogs {
            for case in &catalog.cases {
                match self.state(suite, &case.filter) {
                    Some(TestRunState::Passed) => passed += 1,
                    Some(TestRunState::Failed | TestRunState::TimedOut) => failed += 1,
                    Some(TestRunState::Running) => running += 1,
                    Some(TestRunState::Cancelled) => cancelled += 1,
                    None => remaining += 1,
                }
            }
        }
        format!(
            "{passed} passed · {failed} failed · {running} running · {remaining} not run · {cancelled} cancelled"
        )
    }
    fn filter_empty_message(&self) -> Option<String> {
        if self.suites.is_empty() {
            return None;
        }
        let mut matched = false;
        for (suite, catalog) in &self.catalogs {
            for case in &catalog.cases {
                if !self.filter.is_empty()
                    && !format!("{} {}", case.label, case.path.as_deref().unwrap_or(""))
                        .to_lowercase()
                        .contains(&self.filter.to_lowercase())
                {
                    continue;
                }
                if self.failed_only
                    && !matches!(
                        self.state(suite, &case.filter),
                        Some(TestRunState::Failed | TestRunState::TimedOut)
                    )
                {
                    continue;
                }
                matched = true;
            }
        }
        if matched {
            None
        } else if self.failed_only {
            Some("No failing tests match the current collected results".into())
        } else if !self.filter.is_empty() {
            Some(format!(
                "No collected tests match filter '{}' · suites remain available",
                self.filter
            ))
        } else {
            None
        }
    }
    fn rows(&self) -> Vec<Row> {
        let mut rows = Vec::new();
        for suite in &self.suites {
            rows.push(Row::Suite(suite.id.clone()));
            if !self.expanded.contains(&suite.id) && self.filter.is_empty() {
                continue;
            }
            if let Some(catalog) = self.catalogs.get(&suite.id) {
                let mut groups: BTreeMap<String, Vec<usize>> = BTreeMap::new();
                for (i, case) in catalog.cases.iter().enumerate() {
                    if !self.filter.is_empty()
                        && !format!("{} {}", case.label, case.path.as_deref().unwrap_or(""))
                            .to_lowercase()
                            .contains(&self.filter.to_lowercase())
                    {
                        continue;
                    }
                    if self.failed_only
                        && !matches!(
                            self.state(&suite.id, &case.filter),
                            Some(TestRunState::Failed | TestRunState::TimedOut)
                        )
                    {
                        continue;
                    }
                    groups
                        .entry(
                            case.path
                                .clone()
                                .unwrap_or_else(|| "Collected tests (source unavailable)".into()),
                        )
                        .or_default()
                        .push(i);
                }
                for (path, indices) in groups {
                    rows.push(Row::File(suite.id.clone(), path.clone()));
                    if self.expanded.contains(&format!("{}:{path}", suite.id))
                        || !self.filter.is_empty()
                    {
                        rows.extend(indices.into_iter().map(|i| Row::Case(suite.id.clone(), i)));
                    }
                }
            }
        }
        rows
    }
    fn selected(&self) -> Option<Row> {
        self.rows().get(self.selection).cloned()
    }
    fn suite(&self, id: &str) -> Option<TestSuite> {
        self.suites.iter().find(|s| s.id == id).cloned()
    }
}
impl super::state::DevTuiState {
    pub(super) fn open_test_explorer(&mut self) {
        self.test_explorer.open = true;
        self.test_explorer.requested = true;
        self.test_explorer.last = None;
    }
    fn test_request(&mut self, worker: &super::snapshot::SnapshotWorker, request: Request) {
        self.test_explorer.snapshot_pending = matches!(&request, Request::Snapshot);
        match worker.test_explorer(request) {
            Ok(rx) => self.test_explorer.pending = Some(rx),
            Err(e) => self.test_explorer.notice = Some(e),
        }
    }
    fn collect_test_suite(&mut self, id: &str) {
        let Some(suite) = self.test_explorer.suite(id) else {
            return;
        };
        if self.test_explorer.collector.is_some() {
            return;
        }
        let root = std::path::PathBuf::from(&self.snapshot_root);
        let paths = self.test_explorer.paths.clone();
        let id = id.to_owned();
        let cancel = Arc::new(AtomicBool::new(false));
        let cancelled = cancel.clone();
        let (tx, rx) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let result = crate::testing::explorer::collect(&root, &suite, &paths, &cancelled)
                .map(|c| (id, c));
            let _ = tx.send(result);
        });
        self.test_explorer.collector = Some(rx);
        self.test_explorer.cancel = Some(cancel);
        self.test_explorer.notice = Some(
            "Collecting individual tests; builds/imports may run · Esc cancels collection".into(),
        );
    }
    pub(super) fn poll_test_explorer(&mut self, worker: &super::snapshot::SnapshotWorker) -> bool {
        if !self.test_explorer.open {
            return false;
        }
        let v = &mut self.test_explorer;
        let mut changed = false;
        if let Some(rx) = &v.collector {
            match rx.try_recv() {
                Ok(result) => {
                    v.collector = None;
                    v.cancel = None;
                    match result {
                        Ok((suite, catalog)) => {
                            for c in &catalog.cases {
                                v.expanded.insert(format!(
                                    "{suite}:{}",
                                    c.path
                                        .as_deref()
                                        .unwrap_or("Collected tests (source unavailable)")
                                ));
                            }
                            v.notice = Some(format!(
                                "Collected {} tests{} · {}",
                                catalog.cases.len(),
                                if catalog.truncated {
                                    " (first 4096)"
                                } else {
                                    ""
                                },
                                catalog.command
                            ));
                            v.catalogs.insert(suite, catalog);
                        }
                        Err(e) => v.notice = Some(e),
                    }
                    changed = true;
                }
                Err(TryRecvError::Empty) => {}
                Err(_) => {
                    v.collector = None;
                    v.notice = Some("Test collector stopped".into());
                    changed = true;
                }
            }
        }
        if let Some(rx) = &v.pending {
            let result = match rx.try_recv() {
                Ok(r) => r,
                Err(TryRecvError::Empty) => return changed,
                Err(_) => Err("Test worker stopped".into()),
            };
            v.pending = None;
            match result {
                Ok(Response::Snapshot(suites, paths, runs)) => {
                    v.suites = suites;
                    v.paths = paths;
                    v.runs = runs;
                    if let Some(id) = &v.running
                        && v.runs
                            .iter()
                            .any(|r| &r.id == id && r.state != TestRunState::Running)
                    {
                        v.running = None;
                    }
                }
                Ok(Response::Started(run)) => {
                    v.running = Some(run.id.clone());
                    v.runs.push(run);
                    v.last = None;
                    v.notice = Some("Selected tests started".into());
                }
                Ok(Response::Cancelled) => {
                    v.queue.clear();
                    v.last = None;
                    v.notice = Some("Cancellation requested".into());
                }
                Ok(Response::Output(text)) => {
                    v.output = Some(text);
                    v.scroll = 0;
                }
                Ok(Response::Jump(index)) => {
                    v.open = false;
                    self.editor_buffer_index = index;
                    self.refresh_editor_projection();
                    self.enter_code_edit_normal();
                    return true;
                }
                Err(e) => {
                    v.queue.clear();
                    v.notice = Some(e);
                }
            }
            changed = true;
        }
        let v = &mut self.test_explorer;
        if v.pending.is_none()
            && v.running.is_none()
            && let Some((suite, case)) = v.queue.pop_front()
        {
            self.test_request(worker, Request::Run(suite, Some(case)));
            return true;
        }
        if v.pending.is_none()
            && (v.requested
                || v.last
                    .is_none_or(|t| t.elapsed() > Duration::from_millis(500)))
        {
            v.requested = false;
            v.last = Some(Instant::now());
            self.test_request(worker, Request::Snapshot);
            return true;
        }
        changed
    }
}
pub(super) fn key(
    state: &mut super::state::DevTuiState,
    worker: &super::snapshot::SnapshotWorker,
    code: KeyCode,
    _modifiers: KeyModifiers,
) {
    let v = &mut state.test_explorer;
    if code == KeyCode::Char('c') && !v.filtering && v.output.is_none() {
        state.coverage.request = true;
        return;
    }
    if v.filtering {
        match code {
            KeyCode::Esc | KeyCode::Enter => v.filtering = false,
            KeyCode::Backspace => {
                v.filter.pop();
                v.selection = 0;
            }
            KeyCode::Char(c) if !c.is_control() && v.filter.len() < 256 => {
                v.filter.push(c);
                v.selection = 0;
            }
            _ => {}
        }
        return;
    }
    if v.output.is_some() {
        match code {
            KeyCode::Esc => v.output = None,
            KeyCode::Down | KeyCode::Char('j') => v.scroll = v.scroll.saturating_add(1),
            KeyCode::Up | KeyCode::Char('k') => v.scroll = v.scroll.saturating_sub(1),
            KeyCode::PageDown => v.scroll = v.scroll.saturating_add(10),
            KeyCode::PageUp => v.scroll = v.scroll.saturating_sub(10),
            _ => {}
        }
        return;
    }
    if code == KeyCode::Esc {
        if let Some(cancel) = &v.cancel {
            cancel.store(true, Ordering::Release);
        }
        v.collector = None;
        v.cancel = None;
        v.open = false;
        return;
    }
    if v.pending.is_some()
        && !v.snapshot_pending
        && !matches!(
            code,
            KeyCode::Up | KeyCode::Down | KeyCode::Char('j' | 'k') | KeyCode::Tab
        )
    {
        return;
    }
    let mut request = None;
    let mut collect = None;
    match code {
        KeyCode::Char('/') => {
            v.filtering = true;
        }
        KeyCode::Up | KeyCode::Char('k') => v.selection = v.selection.saturating_sub(1),
        KeyCode::Down | KeyCode::Char('j') => {
            v.selection = (v.selection + 1).min(v.rows().len().saturating_sub(1))
        }
        KeyCode::Tab => {
            v.failed_only = !v.failed_only;
            v.selection = 0;
        }
        KeyCode::Enter | KeyCode::Char(' ') => match v.selected() {
            Some(Row::Suite(id)) => {
                if !v.expanded.remove(&id) {
                    v.expanded.insert(id.clone());
                    if !v.catalogs.contains_key(&id) {
                        collect = Some(id);
                    }
                }
            }
            Some(Row::File(id, path)) => {
                let key = format!("{id}:{path}");
                if !v.expanded.remove(&key) {
                    v.expanded.insert(key);
                }
            }
            Some(Row::Case(id, i)) => {
                if let Some(c) = v.catalogs.get(&id).and_then(|c| c.cases.get(i)) {
                    request = Some(Request::Jump(c.clone()));
                }
            }
            None => {}
        },
        KeyCode::Char('d') => {
            collect = match v.selected() {
                Some(Row::Suite(id) | Row::File(id, _) | Row::Case(id, _)) => Some(id),
                None => None,
            };
        }
        KeyCode::Char('r' | 'f') => {
            if v.running.is_some() {
                v.notice = Some("Wait for the current run, or cancel it with x".into());
                return;
            }
            if let Some(row) = v.selected() {
                let (id, chosen) = match &row {
                    Row::Suite(id) => (id.clone(), None),
                    Row::File(id, path) => (id.clone(), Some((Some(path.clone()), None))),
                    Row::Case(id, i) => (id.clone(), Some((None, Some(*i)))),
                };
                if let Some(suite) = v.suite(&id) {
                    if code == KeyCode::Char('r') && chosen.is_none() {
                        request = Some(Request::Run(suite, None));
                    } else if let Some(catalog) = v.catalogs.get(&id) {
                        let cases = catalog
                            .cases
                            .iter()
                            .enumerate()
                            .filter(|(i, c)| {
                                if code == KeyCode::Char('f') {
                                    return matches!(
                                        v.state(&id, &c.filter),
                                        Some(TestRunState::Failed | TestRunState::TimedOut)
                                    );
                                }
                                match &chosen {
                                    Some((Some(path), _)) => {
                                        c.path
                                            .as_deref()
                                            .unwrap_or("Collected tests (source unavailable)")
                                            == path
                                    }
                                    Some((_, Some(index))) => i == index,
                                    _ => true,
                                }
                            })
                            .map(|(_, c)| c.clone())
                            .collect::<Vec<_>>();
                        if cases.len() > 64 {
                            v.notice =
                                Some("Select a suite to run more than 64 cases together".into());
                        } else if cases.is_empty() {
                            v.notice = Some("No matching collected tests".into());
                        } else {
                            v.queue
                                .extend(cases.into_iter().map(|case| (suite.clone(), case)));
                        }
                    } else {
                        v.notice = Some("Collect this suite first with d".into());
                    }
                }
            }
        }
        KeyCode::Char('x') => {
            if let Some(id) = v.running.clone() {
                request = Some(Request::Cancel(id));
            }
        }
        KeyCode::Char('o') => {
            if let Some(Row::Case(suite, i)) = v.selected() {
                if let Some(case) = v.catalogs.get(&suite).and_then(|c| c.cases.get(i))
                    && let Some(run) = v
                        .runs
                        .iter()
                        .rev()
                        .find(|r| r.suite == suite && r.filter.as_deref() == Some(&case.filter))
                {
                    request = Some(Request::Output(run.id.clone()));
                }
            } else if let Some(run) = v.runs.last() {
                request = Some(Request::Output(run.id.clone()));
            }
        }
        _ => {}
    }
    if let Some(id) = collect {
        state.collect_test_suite(&id);
    }
    if let Some(request) = request {
        state.test_request(worker, request);
    }
}
fn marker(state: Option<TestRunState>) -> &'static str {
    match state {
        Some(TestRunState::Passed) => "✓ passed",
        Some(TestRunState::Failed) => "× failed",
        Some(TestRunState::Running) => "▶ running",
        Some(TestRunState::Cancelled) => "cancelled",
        Some(TestRunState::TimedOut) => "timed out",
        None => "not run",
    }
}
pub(super) fn render(
    frame: &mut ratatui::Frame<'_>,
    state: &super::state::DevTuiState,
    area: ratatui::layout::Rect,
) {
    let v = &state.test_explorer;
    let mut body = Vec::new();
    if let Some(output) = &v.output {
        body.extend(output.lines().map(str::to_owned));
    } else {
        body.push(format!(
            "{} · {} queued · Filter: {}{}",
            if v.failed_only {
                "Failed tests"
            } else {
                "All tests"
            },
            v.queue.len(),
            v.filter,
            if v.filtering { " [typing]" } else { "" }
        ));
        if !v.catalogs.is_empty() {
            body.push(v.outcome_summary());
        }
        let rows = v.rows();
        let visible = usize::from(area.height).saturating_sub(10).max(1);
        let selection = v.selection.min(rows.len().saturating_sub(1));
        for (i, row) in rows
            .iter()
            .enumerate()
            .skip(selection.saturating_sub(visible - 1))
            .take(visible)
        {
            let label = match row {
                Row::Suite(id) => format!(
                    "{} {id} · {}",
                    if v.expanded.contains(id) {
                        "▾"
                    } else {
                        "▸"
                    },
                    v.catalogs
                        .get(id)
                        .map_or("not collected".into(), |c| format!(
                            "{} tests",
                            c.cases.len()
                        ))
                ),
                Row::File(_, path) => format!(
                    "  {path}{}",
                    state
                        .coverage
                        .report
                        .as_ref()
                        .and_then(|r| r.files.get(path))
                        .map_or(String::new(), |f| format!(" · coverage {}", f.summary()))
                ),
                Row::Case(id, i) => v
                    .catalogs
                    .get(id)
                    .and_then(|c| c.cases.get(*i))
                    .map_or(String::new(), |c| {
                        format!("    {} · {}", c.label, marker(v.state(id, &c.filter)))
                    }),
            };
            body.push(format!(
                "{} {label}",
                if i == selection { "›" } else { " " }
            ));
        }
        if rows.is_empty() {
            body.push("No detected test suites".into());
        } else if rows.iter().all(|row| matches!(row, Row::Suite(_)))
            && let Some(message) = v.filter_empty_message()
        {
            body.push(message);
        }
    }
    let compact = area.width <= 48 || area.height <= 14;
    let help = if v.output.is_some() {
        if compact {
            "PgUp/PgDn scroll · Esc tree"
        } else {
            "j/k or PgUp/PgDn scroll · Esc returns to test tree"
        }
    } else if compact {
        "r run · Enter open · Ctrl-K all"
    } else {
        "c coverage · / filter · Enter expand/source · d collect · r run selection · f rerun failures · o output · x cancel · Tab failed · Esc"
    };
    let footer = if compact {
        let mut rows = Vec::new();
        if v.pending.is_some() {
            rows.push("Refreshing tests…".to_string());
        } else if let Some(message) = &v.notice {
            rows.push(message.clone());
        }
        rows.push(help.to_string());
        rows
    } else {
        let mut rows = vec![help.to_string()];
        if let Some(message) = &v.notice {
            rows.insert(0, message.clone());
        }
        if v.pending.is_some() {
            rows.insert(0, "Refreshing test status…".into());
        }
        rows
    };
    super::repository_manager::draw(
        frame,
        area,
        " TEST EXPLORER ",
        body,
        footer,
        if v.output.is_some() { v.scroll } else { 0 },
    );
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testing::TestFramework;
    use crate::tui::DevTuiState;
    use glass_browser::cli::args::TuiLayout;
    use ratatui::{Terminal, backend::TestBackend, layout::Rect};
    use std::sync::atomic::{AtomicU64, Ordering};

    static NEXT_ROOT: AtomicU64 = AtomicU64::new(0);

    fn state() -> DevTuiState {
        let sequence = NEXT_ROOT.fetch_add(1, Ordering::Relaxed);
        let root = std::env::temp_dir().join(format!(
            "glass-test-explorer-test-{}-{sequence}",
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
    fn short_explorer_preserves_selected_test_progress_and_run_action() {
        let mut state = state();
        let suite = TestSuite {
            id: "unit".into(),
            name: "unit".into(),
            framework: TestFramework::Pytest,
            program: "pytest".into(),
            arguments: Vec::new(),
            source: "pytest.ini".into(),
        };
        state.test_explorer.suites = vec![suite];
        state.test_explorer.expanded.insert("unit".into());
        state
            .test_explorer
            .expanded
            .insert("unit:tests/test_invoice.py".into());
        state.test_explorer.catalogs.insert(
            "unit".into(),
            Catalog {
                cases: vec![Case {
                    label: "test_invoice_023_settles".into(),
                    filter: "tests/test_invoice.py::test_invoice_023_settles".into(),
                    path: Some("tests/test_invoice.py".into()),
                    line: 23,
                    hash: None,
                }],
                truncated: false,
                command: "pytest".into(),
            },
        );
        state.test_explorer.selection = 2;
        state.test_explorer.notice = Some("Collected 1 test".into());
        let (_tx, rx) = std::sync::mpsc::channel();
        state.test_explorer.pending = Some(rx);

        let short = text(&state, 42, 12);
        assert!(short.contains("test_invoice_023"), "{short}");
        assert!(short.contains("Refreshing tests"), "{short}");
        assert!(short.contains("r run"), "{short}");
        assert!(!short.contains("rerun failures"), "{short}");

        let resized = text(&state, 42, 20);
        assert!(resized.contains("test_invoice_023"), "{resized}");
        assert_eq!(state.test_explorer.selection, 2);
    }
}

#[cfg(test)]
mod outcome_tests {
    use super::*;

    fn case(filter: &str) -> Case {
        Case {
            label: filter.into(),
            filter: filter.into(),
            path: Some("tests/test_service.py".into()),
            line: 1,
            hash: None,
        }
    }

    #[test]
    fn outcome_summary_matches_visible_case_states() {
        let mut view = View::default();
        view.catalogs.insert(
            "pytest".into(),
            Catalog {
                cases: vec![
                    case("pass"),
                    case("fail"),
                    case("run"),
                    case("wait"),
                    case("stop"),
                ],
                truncated: false,
                command: "pytest".into(),
            },
        );
        for (filter, state) in [
            ("pass", TestRunState::Passed),
            ("fail", TestRunState::Failed),
            ("run", TestRunState::Running),
            ("stop", TestRunState::Cancelled),
        ] {
            view.runs.push(Run {
                id: filter.into(),
                suite: "pytest".into(),
                filter: Some(filter.into()),
                state,
            });
        }
        assert_eq!(
            view.outcome_summary(),
            "1 passed · 1 failed · 1 running · 1 not run · 1 cancelled"
        );
    }
}

#[cfg(test)]
mod filter_empty_tests {
    use super::*;

    fn case(filter: &str) -> Case {
        Case {
            label: filter.into(),
            filter: filter.into(),
            path: Some("tests/test_service.py".into()),
            line: 1,
            hash: None,
        }
    }

    #[test]
    fn filtered_empty_states_are_explained_without_hiding_suites() {
        let mut view = View::default();
        view.suites.push(TestSuite {
            id: "pytest".into(),
            name: "pytest".into(),
            framework: crate::testing::TestFramework::Pytest,
            program: "pytest".into(),
            arguments: Vec::new(),
            source: "pytest.ini".into(),
        });
        view.catalogs.insert(
            "pytest".into(),
            Catalog {
                cases: vec![case("alpha")],
                truncated: false,
                command: "pytest".into(),
            },
        );
        view.failed_only = true;
        assert_eq!(
            view.filter_empty_message().as_deref(),
            Some("No failing tests match the current collected results")
        );
        view.failed_only = false;
        view.filter = "missing".into();
        assert_eq!(
            view.filter_empty_message().as_deref(),
            Some("No collected tests match filter 'missing' · suites remain available")
        );
        view.filter = "alpha".into();
        assert_eq!(view.filter_empty_message(), None);
    }
}
