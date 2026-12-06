//! Pull request review in the terminal. Feedback always gets an explicit preview.
use crate::github::pr_workbench::{self as service, Anchor, Detail, Pull, Thread, Write};
use crossterm::event::{KeyCode, KeyModifiers};
use std::{
    path::Path,
    sync::{
        Arc,
        mpsc::{Receiver, TryRecvError},
    },
};
#[derive(Clone, Copy, Default, PartialEq, Eq)]
enum Pane {
    #[default]
    Summary,
    Files,
    Diff,
    Threads,
    Discussion,
    Checks,
    Drafts,
    Saved,
}
impl Pane {
    fn next(self) -> Self {
        match self {
            Self::Summary => Self::Files,
            Self::Files => Self::Threads,
            Self::Threads | Self::Discussion => Self::Checks,
            Self::Checks | Self::Diff | Self::Drafts | Self::Saved => Self::Summary,
        }
    }
    fn label(self) -> &'static str {
        match self {
            Self::Summary => "Summary",
            Self::Files => "Files",
            Self::Diff => "Diff",
            Self::Threads => "Threads",
            Self::Discussion => "Discussion",
            Self::Checks => "Checks",
            Self::Drafts => "Draft review",
            Self::Saved => "Saved drafts",
        }
    }
}
use super::pr_drafts::{Delivery, Draft, Kind as Compose, Record};
mod drafts;
mod lifecycle;
pub(super) enum Request {
    List(std::path::PathBuf),
    Load {
        repository: String,
        number: u64,
        page: u32,
        after: Option<String>,
        expected: Option<(String, String)>,
    },
    More(Arc<Detail>, Thread),
    Publish(Arc<Detail>, Write),
    LifecyclePrepare {
        repository: String,
        number: Option<u64>,
        expected: Option<(String, String)>,
        action: crate::github::pr_lifecycle::Action,
    },
    LifecycleApply(crate::github::pr_lifecycle::Plan),
}
pub(super) enum Response {
    Listed(
        String,
        Vec<Pull>,
        std::collections::BTreeMap<String, Record>,
        std::path::PathBuf,
    ),
    Loaded(Arc<Detail>, Option<String>),
    More(Thread),
    LifecyclePrepared(crate::github::pr_lifecycle::Plan),
    LifecycleChanged(String),
    Published {
        clear_comments: bool,
        clear_draft: bool,
    },
}
#[derive(Default)]
pub(super) struct View {
    pub open: bool,
    pub requested: bool,
    pub pending: Option<Receiver<Result<Response, String>>>,
    repository: String,
    pulls: Vec<Pull>,
    pull_selection: usize,
    detail: Option<Arc<Detail>>,
    pane: Pane,
    selection: usize,
    file_selection: usize,
    thread_selection: usize,
    rows: Vec<(String, Option<Anchor>)>,
    diff_title: String,
    thread_diff: bool,
    thread_cursor: Option<String>,
    previous_cursors: Vec<Option<String>>,
    next_history: Option<Vec<Option<String>>>,
    review_scroll: usize,
    draft: Option<Draft>,
    confirmation: Option<Write>,
    notice: Option<String>,
    refresh: bool,
    record: Record,
    store: Option<super::pr_drafts::Store>,
    compose_visible: bool,
    deletion: Option<drafts::Deletion>,
    saved_text: Option<String>,
    lifecycle: lifecycle::View,
}
pub(super) fn execute(root: &Path, request: Request) -> Result<Response, String> {
    let run = || -> crate::development::DevelopmentResult<Response> {
        Ok(match request {
            Request::List(path) => {
                let records = super::pr_drafts::read(&path)
                    .map_err(crate::development::DevelopmentError::Config)?;
                let (repo, pulls) = service::list(root)?;
                Response::Listed(repo, pulls, records, path)
            }
            Request::Load {
                repository,
                number,
                page,
                after,
                expected,
            } => {
                let detail = service::detail(root, &repository, number, page, after.as_deref())?;
                if expected.is_some_and(|(head, base)| {
                    head != detail.pull.head_ref_oid || base != detail.pull.base_ref_oid
                }) {
                    return Err(crate::development::DevelopmentError::Conflict(
                        "PR head changed. Refresh the review before changing pages.".into(),
                    ));
                }
                Response::Loaded(Arc::new(detail), after)
            }
            Request::More(detail, thread) => {
                Response::More(service::more_comments(root, &detail, &thread)?)
            }
            Request::LifecyclePrepare {
                repository,
                number,
                expected,
                action,
            } => Response::LifecyclePrepared(
                crate::github::pr_lifecycle::prepare(
                    root,
                    &repository,
                    number,
                    expected.as_ref().map(|(h, b)| (h.as_str(), b.as_str())),
                    action,
                )
                .map_err(crate::development::DevelopmentError::InvalidInput)?,
            ),
            Request::LifecycleApply(plan) => Response::LifecycleChanged(
                crate::github::pr_lifecycle::apply(root, &plan)
                    .map_err(crate::development::DevelopmentError::Process)?,
            ),
            Request::Publish(detail, action) => {
                service::write(root, &detail, &action)?;
                Response::Published {
                    clear_comments: matches!(&action, Write::BatchReview { .. }),
                    clear_draft: !matches!(&action, Write::Resolve { .. }),
                }
            }
        })
    };
    run().map_err(|e| e.to_string())
}
impl View {
    fn load(&self, page: u32, after: Option<String>, pin: bool) -> Option<Request> {
        let d = self.detail.as_ref()?;
        Some(Request::Load {
            repository: d.repository.clone(),
            number: d.pull.number,
            page,
            after,
            expected: pin.then(|| (d.pull.head_ref_oid.clone(), d.pull.base_ref_oid.clone())),
        })
    }
    fn action(&self) -> Option<Write> {
        let draft = self.draft.as_ref()?;
        let body = draft.body.clone();
        Some(match &draft.kind {
            Compose::Inline(anchor) => Write::Comment {
                anchor: anchor.clone(),
                body,
            },
            Compose::Reply(comment) => Write::Reply {
                comment: *comment,
                body,
            },
            Compose::Review(event) => Write::BatchReview {
                event: event.clone(),
                body,
                comments: self.record.comments.clone(),
            },
        })
    }
}
impl super::state::DevTuiState {
    pub(super) fn open_pr_review(&mut self) {
        if !self.persist_pr_review() {
            return;
        }
        self.pr_review.record = Record::default();
        self.pr_review.compose_visible = false;
        self.pr_review.open = true;
        self.pr_review.requested = true;
        self.pr_review.detail = None;
        self.pr_review.confirmation = None;
        self.pr_review.draft = None;
        self.pr_review.notice = None;
        self.pr_review.lifecycle = Default::default();
    }
    fn queue_pr_review(&mut self, worker: &super::snapshot::SnapshotWorker, request: Request) {
        if matches!(&request, Request::Load { .. } | Request::List(_)) && !self.persist_pr_review()
        {
            return;
        }
        match worker.pr_review(request) {
            Ok(rx) => self.pr_review.pending = Some(rx),
            Err(e) => {
                self.pr_review.record.delivery = Delivery::Draft;
                self.pr_review.notice = Some(e);
            }
        }
    }
    pub(super) fn poll_pr_review(&mut self, worker: &super::snapshot::SnapshotWorker) -> bool {
        let view = &mut self.pr_review;
        if view.pending.is_none() {
            if view.requested {
                view.requested = false;
                let path = match self.workspace.try_lock() {
                    Ok(ws) => ws
                        .project()
                        .timeline()
                        .path()
                        .with_file_name("pr-review-drafts.json"),
                    Err(e) if e.to_string().contains("workspace busy") => {
                        view.requested = true;
                        return false;
                    }
                    Err(e) => {
                        view.notice = Some(e.to_string());
                        return true;
                    }
                };
                self.queue_pr_review(worker, Request::List(path));
                return true;
            }
            if view.refresh {
                view.refresh = false;
                if let Some(request) = view.load(
                    view.detail.as_ref().map_or(1, |d| d.file_page),
                    view.thread_cursor.clone(),
                    false,
                ) {
                    self.queue_pr_review(worker, request);
                    return true;
                }
            }
        }
        let Some(rx) = &view.pending else {
            return false;
        };
        let result = match rx.try_recv() {
            Ok(r) => r,
            Err(TryRecvError::Empty) => return false,
            Err(_) => Err("PR review worker stopped".into()),
        };
        view.pending = None;
        match result {
            Ok(Response::Listed(repo, pulls, records, path)) => {
                if view.store.is_none() {
                    view.store = Some(super::pr_drafts::Store::new(path, records));
                }
                view.repository = repo;
                view.pulls = pulls;
                view.pull_selection = view.pull_selection.min(view.pulls.len().saturating_sub(1));
            }
            Ok(Response::Loaded(detail, after)) => {
                if let Err(error) = view.replace_detail(detail, after) {
                    view.notice = Some(error);
                }
            }

            Ok(Response::LifecyclePrepared(plan)) => {
                view.lifecycle.plan = Some(plan);
                view.notice = None;
            }
            Ok(Response::LifecycleChanged(message)) => {
                view.lifecycle = Default::default();
                view.notice = Some(message);
                if view.detail.is_some() {
                    view.refresh = true;
                } else {
                    view.requested = true;
                }
            }
            Ok(Response::More(thread)) => {
                if let Some(detail) = view.detail.as_mut()
                    && let Some(old) = Arc::make_mut(detail)
                        .threads
                        .iter_mut()
                        .find(|t| t.id == thread.id)
                {
                    let mut comments = old.comments.clone();
                    for c in thread.comments.iter() {
                        if comments.len() >= 200 {
                            break;
                        }
                        if !comments.iter().any(|old| old.id == c.id) {
                            comments.push(c.clone());
                        }
                    }
                    let mut updated = thread;
                    updated.comments = comments;
                    if updated.comments.len() >= 200 {
                        updated.more_comments = None;
                        view.notice = Some("Showing the first 200 comments in this thread".into());
                    }
                    *old = updated;
                }
            }
            Ok(Response::Published {
                clear_comments,
                clear_draft,
            }) => {
                if clear_comments {
                    view.record.comments.clear();
                }
                if clear_draft {
                    view.draft = None;
                    view.record.composing = None;
                    view.compose_visible = false;
                    view.record.delivery = Delivery::Draft;
                }
                view.confirmation = None;
                view.notice = Some("Review feedback published · refreshing".into());
                if let Some(request) = view.load(
                    view.detail.as_ref().map_or(1, |d| d.file_page),
                    view.thread_cursor.clone(),
                    false,
                ) {
                    self.queue_pr_review(worker, request);
                }
            }
            Err(e) => {
                view.lifecycle.plan = None;
                view.next_history = None;
                if view.record.delivery == Delivery::Submitting {
                    view.record.delivery = if e.contains("Review was not sent")
                        || e.contains("head or state changed")
                        || e.contains("Repository changed")
                    {
                        Delivery::Draft
                    } else {
                        Delivery::Uncertain
                    };
                }
                view.notice = Some(e);
                view.confirmation = None;
            }
        }
        self.persist_pr_review();
        true
    }
}
fn wrapped_lines(text: &str, width: u16) -> usize {
    text.lines()
        .map(|line| {
            ratatui::text::Line::from(line)
                .width()
                .max(1)
                .div_ceil(usize::from(width.saturating_sub(2).max(1)))
        })
        .sum()
}
pub(super) fn handle_key(
    state: &mut super::state::DevTuiState,
    worker: &super::snapshot::SnapshotWorker,
    code: KeyCode,
    modifiers: KeyModifiers,
) {
    handle_key_inner(state, worker, code, modifiers);
    state.persist_pr_review();
}
fn handle_key_inner(
    state: &mut super::state::DevTuiState,
    worker: &super::snapshot::SnapshotWorker,
    code: KeyCode,
    modifiers: KeyModifiers,
) {
    if lifecycle::key(state, worker, code, modifiers) {
        return;
    }
    let view = &mut state.pr_review;
    if view.pending.is_some() {
        return;
    }
    if view.deletion.is_some() || view.confirmation.is_some() {
        drafts::confirm(state, worker, code);
        return;
    }
    if view.compose_visible
        && let Some(draft) = &mut view.draft
    {
        match code {
            KeyCode::Esc => {
                view.compose_visible = false;
                view.notice = Some("Draft saved locally · E resumes editing".into());
            }
            KeyCode::Char('s') if modifiers == KeyModifiers::CONTROL => {
                if draft.body.trim().is_empty()
                    && !matches!(&draft.kind,Compose::Review(event) if event=="APPROVE")
                {
                    view.notice = Some("Enter review feedback before continuing".into());
                } else {
                    view.review_scroll = 0;
                    view.confirmation = view.action();
                    view.notice = None;
                }
            }
            KeyCode::PageDown => view.review_scroll = view.review_scroll.saturating_add(5),
            KeyCode::PageUp => view.review_scroll = view.review_scroll.saturating_sub(5),
            KeyCode::Backspace => {
                draft.body.pop();
            }
            KeyCode::Enter => {
                if draft.body.len() < 16 * 1024 {
                    draft.body.push('\n');
                }
            }
            KeyCode::Char(c)
                if !c.is_control()
                    && (modifiers.is_empty() || modifiers == KeyModifiers::SHIFT)
                    && draft.body.len() + c.len_utf8() <= 16 * 1024 =>
            {
                draft.body.push(c);
            }
            _ => {}
        }
        return;
    }
    if view.detail.is_none() {
        match code {
            KeyCode::Esc => view.open = false,
            KeyCode::Up | KeyCode::Char('k') => {
                view.pull_selection = view.pull_selection.saturating_sub(1)
            }
            KeyCode::Down | KeyCode::Char('j') => {
                view.pull_selection =
                    (view.pull_selection + 1).min(view.pulls.len().saturating_sub(1))
            }
            KeyCode::Char('r') => view.requested = true,
            KeyCode::Enter => {
                if let Some(p) = view.pulls.get(view.pull_selection) {
                    let request = Request::Load {
                        repository: view.repository.clone(),
                        number: p.number,
                        page: 1,
                        after: None,
                        expected: Some((p.head_ref_oid.clone(), p.base_ref_oid.clone())),
                    };
                    view.pane = Pane::Summary;
                    view.thread_cursor = None;
                    view.previous_cursors.clear();
                    state.queue_pr_review(worker, request);
                }
            }
            _ => {}
        }
        return;
    }
    if drafts::handle(state, code) {
        return;
    }
    let view = &mut state.pr_review;
    let mut request = None;
    match code {
        KeyCode::Esc => {
            if !state.persist_pr_review() {
                return;
            }
            let view = &mut state.pr_review;
            if view.pane == Pane::Diff {
                view.pane = if view.thread_diff {
                    Pane::Threads
                } else {
                    Pane::Files
                };
                view.selection = if view.thread_diff {
                    view.thread_selection
                } else {
                    view.file_selection
                };
            } else if view.pane == Pane::Discussion {
                view.pane = Pane::Threads;
                view.selection = view.thread_selection;
            } else {
                view.detail = None;
                view.requested = true;
            }
        }
        KeyCode::Tab => {
            view.pane = view.pane.next();
            view.selection = 0;
        }
        KeyCode::Char('f') => {
            view.pane = Pane::Files;
            view.selection = view.file_selection;
        }
        KeyCode::Char('t') => {
            view.pane = Pane::Threads;
            view.selection = view.thread_selection;
        }
        KeyCode::Char('R') => {
            view.refresh = true;
            view.notice = None;
        }
        KeyCode::Up | KeyCode::Char('k') | KeyCode::PageUp => {
            view.selection =
                view.selection
                    .saturating_sub(if code == KeyCode::PageUp { 10 } else { 1 })
        }
        KeyCode::Down | KeyCode::Char('j') | KeyCode::PageDown => {
            let d = view.detail.as_ref().unwrap();
            let count = match view.pane {
                Pane::Files => d.files.len(),
                Pane::Threads => d.threads.len(),
                Pane::Diff => view.rows.len(),
                Pane::Checks => {
                    d.checks
                        .iter()
                        .map(|check| wrapped_lines(&check.name, state.terminal_width))
                        .sum::<usize>()
                        + 5
                }
                Pane::Discussion => d.threads.get(view.thread_selection).map_or(0, |t| {
                    t.comments
                        .iter()
                        .map(|c| wrapped_lines(&c.body, state.terminal_width) + 2)
                        .sum::<usize>()
                        + 5
                }),
                Pane::Summary => wrapped_lines(&d.body, state.terminal_width) + 10,
                Pane::Drafts => view.record.comments.len(),
                Pane::Saved => view.saved_records().len(),
            };
            view.selection = (view.selection + if code == KeyCode::PageDown { 10 } else { 1 })
                .min(count.saturating_sub(1));
        }
        KeyCode::Enter => {
            let d = view.detail.as_ref().unwrap();
            match view.pane {
                Pane::Files => {
                    if let Some(file) = d.files.get(view.selection) {
                        view.file_selection = view.selection;
                        view.diff_title = file.path.clone();
                        view.rows=file.patch.as_ref().map_or_else(||vec![("No patch available (binary, large, or unchanged content). Open the PR URL for the full file.".into(),None)],|patch|service::anchors(&file.path,patch));
                        view.thread_diff = false;
                        view.pane = Pane::Diff;
                        view.selection = 0;
                    }
                }
                Pane::Threads => {
                    view.thread_selection = view.selection;
                    view.pane = Pane::Discussion;
                    view.selection = 0;
                }
                Pane::Discussion => {
                    if let Some(thread) = d.threads.get(view.thread_selection) {
                        view.diff_title = format!(
                            "{} · thread context{}",
                            thread.path,
                            if thread.outdated { " · outdated" } else { "" }
                        );
                        view.rows = thread
                            .comments
                            .first()
                            .map_or_else(Vec::new, |c| service::anchors(&thread.path, &c.hunk));
                        view.thread_diff = true;
                        view.pane = Pane::Diff;
                        view.selection = 0;
                    }
                }
                _ => {}
            }
        }
        KeyCode::Char('n' | 'p') => {
            let d = view.detail.as_ref().unwrap();
            let forward = code == KeyCode::Char('n');
            if view.pane == Pane::Files {
                let page = if forward {
                    d.file_page.saturating_add(1)
                } else {
                    d.file_page.saturating_sub(1).max(1)
                };
                if !forward || d.files.len() == 100 {
                    request = view.load(page, view.thread_cursor.clone(), true);
                }
            } else if view.pane == Pane::Threads {
                if forward {
                    if let Some(after) = d.next_threads.clone() {
                        let mut history = view.previous_cursors.clone();
                        history.push(view.thread_cursor.clone());
                        view.next_history = Some(history);
                        request = view.load(d.file_page, Some(after), true);
                    }
                } else if let Some(after) = view.previous_cursors.last().cloned() {
                    let mut history = view.previous_cursors.clone();
                    history.pop();
                    view.next_history = Some(history);
                    request = view.load(d.file_page, after, true);
                }
            }
        }
        KeyCode::Char('m') if matches!(view.pane, Pane::Threads | Pane::Discussion) => {
            let d = view.detail.as_ref().unwrap();
            if let Some(thread) = d.threads.get(if view.pane == Pane::Discussion {
                view.thread_selection
            } else {
                view.selection
            }) && thread.more_comments.is_some()
                && thread.comments.len() < 200
            {
                request = Some(Request::More(d.clone(), thread.clone()));
            }
        }
        KeyCode::Char('r') if matches!(view.pane, Pane::Threads | Pane::Discussion) => {
            if let Some(comment) = view
                .detail
                .as_ref()
                .unwrap()
                .threads
                .get(if view.pane == Pane::Discussion {
                    view.thread_selection
                } else {
                    view.selection
                })
                .and_then(|t| t.comments.first())
            {
                view.begin_draft(Compose::Reply(comment.id), String::new(), None);
            }
        }
        KeyCode::Char('x') if matches!(view.pane, Pane::Threads | Pane::Discussion) => {
            if let Some(thread) =
                view.detail
                    .as_ref()
                    .unwrap()
                    .threads
                    .get(if view.pane == Pane::Discussion {
                        view.thread_selection
                    } else {
                        view.selection
                    })
            {
                view.review_scroll = 0;
                view.confirmation = Some(Write::Resolve {
                    thread: thread.id.clone(),
                    resolved: !thread.resolved,
                });
            }
        }
        KeyCode::Char('c') if view.pane == Pane::Diff && !view.thread_diff => {
            if let Some(anchor) = view.rows.get(view.selection).and_then(|(_, a)| a.clone()) {
                view.begin_draft(Compose::Inline(anchor), String::new(), None);
            } else {
                view.notice = Some("Select an added, deleted, or context line to comment".into());
            }
        }
        KeyCode::Char(c @ ('C' | 'A' | 'X')) => {
            view.begin_draft(
                Compose::Review(
                    match c {
                        'A' => "APPROVE",
                        'X' => "REQUEST_CHANGES",
                        _ => "COMMENT",
                    }
                    .into(),
                ),
                String::new(),
                None,
            );
        }
        _ => {}
    }
    if let Some(request) = request {
        state.queue_pr_review(worker, request);
    }
}
pub(super) fn paste(state: &mut super::state::DevTuiState, text: &str) {
    if lifecycle::paste(state, text) {
        return;
    }
    let v = &mut state.pr_review;
    if v.pending.is_some() || v.confirmation.is_some() {
        return;
    }
    if v.compose_visible
        && let Some(draft) = &mut v.draft
    {
        for c in text.chars().filter(|c| !c.is_control() || *c == '\n') {
            if draft.body.len() + c.len_utf8() <= 16 * 1024 {
                draft.body.push(c);
            }
        }
    }
    state.persist_pr_review();
}
fn action_label(action: &Write) -> String {
    match action {
        Write::Comment { anchor, .. } => format!(
            "Inline comment · {}:{} {}",
            anchor.path, anchor.line, anchor.side
        ),
        Write::Reply { comment, .. } => format!("Reply to review comment {comment}"),
        Write::Resolve { thread, resolved } => format!(
            "{} thread {thread}",
            if *resolved { "Resolve" } else { "Reopen" }
        ),
        Write::BatchReview {
            event, comments, ..
        } => format!("Submit {event} review · {} inline comments", comments.len()),
    }
}
fn files_page_label(page: u32, loaded: usize) -> String {
    if loaded == 0 {
        if page == 1 {
            "File page 1 · EMPTY PR · 0 files changed".into()
        } else {
            format!("File page {page} · EMPTY — beyond the last page · p returns")
        }
    } else if loaded == 100 {
        format!("File page {page} · 100 loaded · more may follow · n/p page")
    } else {
        format!("File page {page} · LAST PAGE · {loaded} loaded · no next page")
    }
}
fn thread_triage_summary(threads: &[Thread]) -> String {
    let active = threads.iter().filter(|thread| !thread.resolved).count();
    let resolved = threads.len().saturating_sub(active);
    let outdated = threads.iter().filter(|thread| thread.outdated).count();
    format!("{active} unresolved · {resolved} resolved · {outdated} outdated")
}

fn thread_row(thread: &Thread) -> String {
    let state = if thread.resolved {
        "✓ RESOLVED"
    } else {
        "! ACTIVE"
    };
    format!(
        "{state} · {}:{} {} · {}{}",
        thread.path,
        thread
            .line
            .map(|line| line.to_string())
            .unwrap_or_else(|| "old".into()),
        thread.side,
        if thread.resolved {
            "closed"
        } else {
            "needs reply"
        },
        if thread.outdated {
            " · outdated location remains inspectable"
        } else {
            ""
        }
    )
}

fn prose_lines(text: &str, width: u16) -> Vec<String> {
    glass_tui::markdown::lines(text, usize::from(width).max(1))
        .into_iter()
        .map(|line| {
            line.spans
                .iter()
                .map(|span| span.content.as_ref())
                .collect::<String>()
        })
        .collect()
}

fn fit_label(text: String, width: usize) -> String {
    let mut label = glass_tui::text::clip(&text, width);
    let used = glass_tui::text::width(&label);
    if used < width {
        label.push_str(&" ".repeat(width - used));
    }
    label
}

fn styled_pr_diff_rows(
    rows: &[(String, Option<Anchor>)],
    width: u16,
) -> (Vec<ratatui::text::Line<'static>>, Vec<usize>) {
    let path = rows
        .iter()
        .find_map(|(_, anchor)| anchor.as_ref().map(|anchor| anchor.path.clone()))
        .unwrap_or_else(|| "PR diff".into());
    let compact = width < 64;
    let anchor_width = if compact { 6 } else { 9 };
    let patch = rows
        .iter()
        .map(|(row, _)| row.as_str())
        .collect::<Vec<_>>()
        .join("\n");
    let (text, logical) = super::file_view::render_diff_wrapped_mapped(
        &path,
        &patch,
        width.saturating_sub(anchor_width as u16).max(8),
    );
    let mut lines = Vec::new();
    for (visual, mut line) in text.lines.into_iter().enumerate() {
        let logical_row = logical[visual];
        let continued = visual > 0 && logical[visual - 1] == logical_row;
        let label = rows
            .get(logical_row)
            .and_then(|(_, anchor)| anchor.as_ref())
            .map(|anchor| {
                let initial = if anchor.side == "LEFT" { 'L' } else { 'R' };
                if compact {
                    format!(
                        "{}{}{} ",
                        if continued { "↪" } else { "" },
                        initial,
                        anchor.line
                    )
                } else {
                    format!(
                        "{}{}:{} ",
                        if continued { "↪" } else { "" },
                        anchor.side,
                        anchor.line
                    )
                }
            })
            .unwrap_or_default();
        let commentable = rows
            .get(logical_row)
            .is_some_and(|(_, anchor)| anchor.is_some());
        line.spans.insert(
            0,
            ratatui::text::Span::styled(
                fit_label(label, anchor_width),
                ratatui::style::Style::default().fg(if commentable {
                    glass_tui::theme::workspace::colors().core
                } else {
                    glass_tui::theme::workspace::colors().muted
                }),
            ),
        );
        lines.push(line);
    }
    (lines, logical)
}

fn render_pr_diff(
    frame: &mut ratatui::Frame<'_>,
    state: &super::state::DevTuiState,
    area: ratatui::layout::Rect,
) {
    use ratatui::{
        style::Style,
        text::Line,
        widgets::{Clear, Paragraph},
    };
    let view = &state.pr_review;
    let colors = glass_tui::theme::workspace::colors();
    let block = glass_tui::theme::workspace::pane(
        " PR DIFF · j/k line · c inline comment · t threads · Esc back ".to_owned(),
    );
    let inner = block.inner(area);
    let (diff_lines, logical) = styled_pr_diff_rows(&view.rows, inner.width);
    let mut lines = vec![
        Line::from(view.diff_title.clone()).style(Style::default().fg(colors.accent_bright)),
        Line::from("L/R anchors identify comment targets; wrapped rows repeat their anchor")
            .style(Style::default().fg(colors.muted)),
    ];
    if let Some(detail) = &view.detail {
        lines.insert(
            0,
            Line::from(format!(
                "{} #{} · head {}",
                detail.repository,
                detail.pull.number,
                &detail.pull.head_ref_oid[..detail.pull.head_ref_oid.len().min(12)]
            ))
            .style(Style::default().fg(colors.accent_bright)),
        );
    }
    if view.pending.is_some() {
        lines.push(Line::from("Loading GitHub data…").style(Style::default().fg(colors.muted)));
    }
    if let Some(notice) = &view.notice {
        lines.extend(
            glass_tui::text::wrap_words(notice, usize::from(inner.width))
                .into_iter()
                .take(2)
                .map(|line| Line::from(line).style(Style::default().fg(colors.text))),
        );
    }
    lines.push(
        Line::from(format!(
            "[{}] {} pending · v review · D drafts · E resume",
            drafts::delivery_label(view.record.delivery),
            view.record.comments.len()
        ))
        .style(Style::default().fg(colors.muted)),
    );
    let capacity = usize::from(inner.height).saturating_sub(lines.len());
    let selected_visual = logical
        .iter()
        .position(|row| *row == view.selection)
        .unwrap_or(0);
    let start = selected_visual.saturating_sub(capacity.saturating_sub(1));
    for (visual, line) in diff_lines
        .into_iter()
        .enumerate()
        .skip(start)
        .take(capacity)
    {
        let selected = logical.get(visual) == Some(&view.selection);
        lines.push(if selected {
            line.style(Style::default().bg(colors.selection))
        } else {
            line
        });
    }
    frame.render_widget(Clear, area);
    frame.render_widget(block, area);
    frame.render_widget(
        Paragraph::new(lines).style(Style::default().bg(colors.background)),
        inner,
    );
}

pub(super) fn render(
    frame: &mut ratatui::Frame<'_>,
    state: &super::state::DevTuiState,
    area: ratatui::layout::Rect,
) {
    let v = &state.pr_review;
    if v.lifecycle.open {
        lifecycle::render(frame, state, area);
        return;
    }
    if v.detail.is_some()
        && v.pane == Pane::Diff
        && v.confirmation.is_none()
        && !v.compose_visible
        && v.deletion.is_none()
    {
        render_pr_diff(frame, state, area);
        return;
    }
    let mut body = Vec::new();
    let mut footer = vec!["j/k select · Enter open · n create PR · r refresh · Esc close".into()];
    let mut scroll = 0;
    let mut focus = None;
    if let Some(d) = &v.detail {
        body.push(format!(
            "{} #{} · {}",
            d.repository, d.pull.number, d.pull.title
        ));
        body.push(format!(
            "{} → {} · head {}",
            d.pull.head_ref_name,
            d.pull.base_ref_name,
            &d.pull.head_ref_oid[..d.pull.head_ref_oid.len().min(12)]
        ));
        body.push(format!("Base {}", d.pull.base_ref_oid));
        body.push(format!(
            "Summary · Files · Threads · Checks    [{}]",
            v.pane.label()
        ));
        footer=vec!["Tab section · f files · t threads · R refresh · M PR actions · C comment / A approve / X request changes · Esc back".into()];
        if let Some(action) = &v.confirmation {
            body.push(action_label(action));
            if matches!(action, Write::BatchReview { .. }) {
                body.extend(
                    v.record
                        .comments
                        .iter()
                        .map(|c| format!("{}:{} {} · {}", c.path, c.line, c.side, c.body)),
                );
            }
            if v.record.delivery == Delivery::Uncertain {
                body.push(
                    "Prior delivery outcome is uncertain. Check the PR before retrying.".into(),
                );
            }
            if let Some(draft) = &v.draft {
                body.extend(draft.body.lines().map(str::to_owned));
            }
            scroll = v.review_scroll;
            footer = vec![format!(
                "Publish to {} #{} @{}? y confirm · n/Esc cancel · PgUp/PgDn review",
                d.repository,
                d.pull.number,
                &d.pull.head_ref_oid[..d.pull.head_ref_oid.len().min(12)]
            )];
            if v.record.delivery == Delivery::Uncertain {
                footer.insert(
                    0,
                    "Prior outcome uncertain: inspect the PR before y retries this submission."
                        .into(),
                );
            }
            if matches!(action, Write::Comment { .. }) {
                footer = vec![
                    "Queue this comment locally? y confirm · n/Esc cancel · PgUp/PgDn review"
                        .into(),
                ];
            }
        } else if v.compose_visible
            && let Some(draft) = &v.draft
        {
            let label = v.action().as_ref().map(action_label).unwrap_or_default();
            body.push(label);
            if let Compose::Inline(anchor) = &draft.kind {
                body.push(format!(
                    "Target · {}:{} {}",
                    anchor.path, anchor.line, anchor.side
                ));
                if let Some((source, _)) = v.rows.iter().find(|(_, row_anchor)| {
                    row_anchor.as_ref().is_some_and(|row_anchor| {
                        row_anchor.path == anchor.path
                            && row_anchor.line == anchor.line
                            && row_anchor.side == anchor.side
                    })
                }) {
                    body.push(format!(
                        "Source excerpt · {}",
                        glass_tui::text::clip(
                            &source
                                .chars()
                                .map(|c| if c.is_control() { ' ' } else { c })
                                .collect::<String>(),
                            usize::from(area.width.saturating_sub(4)).max(1)
                        )
                    ));
                }
            }
            let mut draft_lines: Vec<String> = draft.body.lines().map(str::to_owned).collect();
            if draft.body.is_empty() || draft.body.ends_with('\n') {
                draft_lines.push(String::new());
            }
            if let Some(last) = draft_lines.last_mut() {
                last.push('▌');
            }
            body.extend(draft_lines);
            focus = body.len().checked_sub(1);
            scroll = v.review_scroll;
            footer = vec!["Enter new line · Ctrl-S review · Esc park draft".into()];
            if let Compose::Inline(anchor) = &draft.kind {
                footer.insert(
                    0,
                    format!("Target {}:{} {}", anchor.path, anchor.line, anchor.side),
                );
            }
        } else {
            let available = usize::from(area.height).saturating_sub(12).max(1);
            let start = v.selection.saturating_sub(available - 1);
            match v.pane {
                Pane::Drafts | Pane::Saved => {
                    drafts::render(v, &mut body, &mut footer);
                    scroll = if v.saved_text.is_some() {
                        v.selection
                    } else {
                        0
                    };
                }
                Pane::Summary => {
                    body.push(d.pull.url.clone());
                    body.extend(prose_lines(&d.body, area.width.saturating_sub(3)));
                    scroll = v.selection;
                }
                Pane::Checks => {
                    for check in &d.checks {
                        body.push(format!(
                            "[{}] {}",
                            check.outcome(),
                            glass_tui::text::clip(
                                &check.name,
                                usize::from(area.width.saturating_sub(11)).max(1)
                            )
                        ));
                    }
                    if d.checks.is_empty() {
                        body.push("No checks reported".into());
                    }
                    scroll = v.selection;
                }
                Pane::Files => {
                    body.push(files_page_label(d.file_page, d.files.len()));
                    for (i, file) in d.files.iter().enumerate().skip(start).take(available) {
                        body.push(format!(
                            "{} {} · {}",
                            if i == v.selection { "›" } else { " " },
                            file.path,
                            file.status
                        ));
                    }
                }
                Pane::Diff => {
                    body.push(v.diff_title.clone());
                    for (i, (row, anchor)) in v.rows.iter().enumerate().skip(start).take(available)
                    {
                        body.push(format!(
                            "{} {} {row}",
                            if i == v.selection { "›" } else { " " },
                            anchor
                                .as_ref()
                                .map(|a| format!("{}:{}", a.side, a.line))
                                .unwrap_or_default()
                        ));
                    }
                    footer = vec![
                        "j/k line · PgUp/PgDn page · c inline comment · t threads · Esc back"
                            .into(),
                    ];
                }
                Pane::Threads => {
                    body.push(format!(
                        "{} · {} threads on this page · n/p page · m more comments",
                        thread_triage_summary(&d.threads),
                        d.threads.len()
                    ));
                    for (i, t) in d
                        .threads
                        .iter()
                        .enumerate()
                        .skip(start)
                        .take(available / 2 + 1)
                    {
                        body.push(format!(
                            "{} {}",
                            if i == v.selection { "›" } else { " " },
                            thread_row(t)
                        ));
                        if let Some(c) = t.comments.first() {
                            body.push(format!(
                                "  {}: {}",
                                c.author,
                                c.body.lines().next().unwrap_or_default()
                            ));
                        }
                    }
                    footer=vec!["j/k thread · Enter read comments · r reply · x resolve/reopen · m more comments · n/p page · Tab · Esc".into()];
                }
                Pane::Discussion => {
                    if let Some(t) = d.threads.get(v.thread_selection) {
                        body.push(format!(
                            "{}:{} · {} · {} comments",
                            t.path,
                            t.line.unwrap_or_default(),
                            if t.resolved { "resolved" } else { "open" },
                            t.comments.len()
                        ));
                        for c in &t.comments {
                            body.push(format!("{} · comment {}", c.author, c.id));
                            body.extend(prose_lines(&c.body, area.width.saturating_sub(3)));
                            body.push(String::new());
                        }
                        if t.more_comments.is_some() {
                            body.push("m loads the next comment page".into());
                        }
                    }
                    scroll = v.selection;
                    footer=vec!["j/k or PgUp/PgDn scroll · Enter diff context · r reply · x resolve/reopen · m more comments · Esc threads".into()];
                }
            }
        }
    } else {
        body.push(format!("{} · up to 50 open pull requests", v.repository));
        let available = usize::from(area.height).saturating_sub(9).max(1);
        let start = v.pull_selection.saturating_sub(available - 1);
        for (i, p) in v.pulls.iter().enumerate().skip(start).take(available) {
            body.push(format!(
                "{} #{} [{}] {}",
                if i == v.pull_selection { "›" } else { " " },
                p.number,
                p.readiness(),
                p.title
            ));
        }
        if v.pulls.is_empty() {
            body.push("No open pull requests loaded".into());
        }
    }
    if v.deletion.is_some() {
        body = vec![drafts::deletion_label(v)];
        footer = vec!["Delete this saved draft content? y confirm · n/Esc cancel".into()];
    }
    if v.pending.is_some() {
        footer = vec!["Loading GitHub data…".into()];
    }
    if v.detail.is_some() && !v.compose_visible && v.confirmation.is_none() && v.deletion.is_none()
    {
        footer.push(format!(
            "[{}] {} pending · v review · D drafts · E resume",
            drafts::delivery_label(v.record.delivery),
            v.record.comments.len()
        ));
    }
    if let Some(notice) = &v.notice {
        let notice = notice
            .strip_prefix("development process error: ")
            .unwrap_or(notice);
        let notice = notice
            .strip_prefix("Review was not sent: development conflict: ")
            .map(|reason| format!("Review not sent · {reason}"))
            .unwrap_or_else(|| notice.to_owned());
        let width = if focus.is_some() && area.height >= 16 {
            area.width.saturating_sub(4).clamp(1, 84)
        } else {
            area.width
        };
        let mut lines: Vec<_> =
            glass_tui::text::wrap_words(&notice, usize::from(width.saturating_sub(2).max(1)))
                .into_iter()
                .take(2)
                .collect();
        lines.extend(footer);
        footer = lines;
    }
    if let Some(focus) = focus {
        super::repository_manager::draw_focused(
            frame,
            area,
            " PULL REQUEST WORKBENCH ",
            body,
            footer,
            focus,
        );
    } else {
        super::repository_manager::draw(
            frame,
            area,
            " PULL REQUEST WORKBENCH ",
            body,
            footer,
            scroll,
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pr_diff_rows_keep_roles_and_repeat_anchors_when_wrapped() {
        let patch = "@@ -3,2 +3,2 @@\n-old invoice total\n+new invoice total with a very long expression that must wrap at phone width\n context invoice row";
        let rows = service::anchors("src/service.py", patch);
        let (lines, logical) = styled_pr_diff_rows(&rows, 42);
        assert!(lines.len() > rows.len(), "long addition should wrap");
        let added = 2;
        let visual: Vec<_> = logical
            .iter()
            .enumerate()
            .filter_map(|(visual, row)| (*row == added).then_some(visual))
            .collect();
        assert!(visual.len() > 1, "addition should have continuation rows");
        let text = |line: &ratatui::text::Line<'_>| {
            line.spans
                .iter()
                .map(|span| span.content.as_ref())
                .collect::<String>()
        };
        assert!(
            text(&lines[visual[0]]).contains('R'),
            "{:?}",
            text(&lines[visual[0]])
        );
        assert!(
            text(&lines[visual[1]]).contains("↪R"),
            "{:?}",
            text(&lines[visual[1]])
        );
        let deleted = logical.iter().position(|row| *row == 1).unwrap();
        assert!(
            text(&lines[deleted]).contains('L'),
            "{:?}",
            text(&lines[deleted])
        );
        assert!(text(&lines[0]).contains("@@"), "{:?}", text(&lines[0]));
        if !glass_tui::theme::no_color() {
            let colors = glass_tui::theme::workspace::colors();
            assert_eq!(
                lines[visual[0]].spans[1].style.bg,
                Some(colors.diff_add),
                "addition keeps regular diff background"
            );
            assert_eq!(
                lines[deleted].spans[1].style.bg,
                Some(colors.diff_remove),
                "deletion keeps regular diff background"
            );
        }
    }

    #[test]
    fn pr_prose_uses_markdown_structure_at_desktop_and_phone_widths() {
        let markdown = "# Release plan\n- [ ] approve invoice migration\n- [x] write tests\n```python\ndef invoice_total(rows):\n    return sum(row.total for row in rows)\n```\nSee [the migration guide](https://example.invalid/guide).";
        for width in [110, 42] {
            let output = prose_lines(markdown, width).join("\n");
            assert!(output.contains("◆ Release plan"), "{width}: {output}");
            assert!(
                output.contains("□ approve invoice migration"),
                "{width}: {output}"
            );
            assert!(output.contains("✓ write tests"), "{width}: {output}");
            assert!(output.contains("╭─ python"), "{width}: {output}");
            assert!(output.contains("def invoice_total"), "{width}: {output}");
            assert!(output.contains("the migration guide"), "{width}: {output}");
            assert!(!output.contains("- [ ]"), "{width}: {output}");
            assert!(!output.contains("```"), "{width}: {output}");
            assert!(
                !output.contains("[the migration guide]"),
                "{width}: {output}"
            );
        }
    }

    #[test]
    fn thread_triage_surfaces_unresolved_and_outdated_feedback() {
        let comment = |body: &str| crate::github::pr_workbench::Comment {
            id: 1,
            author: "reviewer".into(),
            body: body.into(),
            hunk: String::new(),
        };
        let threads = vec![
            crate::github::pr_workbench::Thread {
                id: "t1".into(),
                path: "src/service.py".into(),
                line: Some(42),
                side: "RIGHT".into(),
                resolved: false,
                outdated: false,
                comments: vec![comment("Please handle the missing tax case")],
                more_comments: None,
            },
            crate::github::pr_workbench::Thread {
                id: "t2".into(),
                path: "src/old.py".into(),
                line: None,
                side: "LEFT".into(),
                resolved: true,
                outdated: true,
                comments: vec![comment("Moved but still worth inspecting")],
                more_comments: None,
            },
        ];
        assert_eq!(
            thread_triage_summary(&threads),
            "1 unresolved · 1 resolved · 1 outdated"
        );
        let active = thread_row(&threads[0]);
        let outdated = thread_row(&threads[1]);
        assert!(active.starts_with("! ACTIVE"), "{active}");
        assert!(active.contains("needs reply"), "{active}");
        assert!(outdated.starts_with("✓ RESOLVED"), "{outdated}");
        assert!(
            outdated.contains("outdated location remains inspectable"),
            "{outdated}"
        );
    }

    #[test]
    fn pull_readiness_is_explicit_before_opening_details() {
        let json = |draft: bool, checks: serde_json::Value| {
            serde_json::json!({
                "number": 9,
                "title": "Fix invoices",
                "headRefOid": "a".repeat(40),
                "headRefName": "feature",
                "baseRefName": "main",
                "baseRefOid": "b".repeat(40),
                "url": "https://example.invalid/pr/9",
                "isDraft": draft,
                "statusCheckRollup": checks,
            })
        };
        let draft: Pull = serde_json::from_value(json(true, serde_json::json!([]))).unwrap();
        assert_eq!(draft.readiness(), "DRAFT");
        let ready: Pull = serde_json::from_value(json(
            false,
            serde_json::json!([{"name":"test","status":"COMPLETED","conclusion":"SUCCESS"}]),
        ))
        .unwrap();
        assert_eq!(ready.readiness(), "READY");
        let failing: Pull = serde_json::from_value(json(
            false,
            serde_json::json!([{"name":"test","status":"COMPLETED","conclusion":"FAILURE"}]),
        ))
        .unwrap();
        assert_eq!(failing.readiness(), "FAIL");
        let running: Pull = serde_json::from_value(json(
            false,
            serde_json::json!([{"context":"test","state":"PENDING"}]),
        ))
        .unwrap();
        assert_eq!(running.readiness(), "RUNNING");
    }

    #[test]
    fn check_rows_lead_with_text_outcomes() {
        let check =
            |name: &str, status: &str, conclusion: &str| crate::github::pr_workbench::Check {
                name: name.into(),
                status: status.into(),
                conclusion: conclusion.into(),
            };
        assert_eq!(check("build", "COMPLETED", "FAILURE").outcome(), "FAILED");
        assert_eq!(check("deploy", "COMPLETED", "SKIPPED").outcome(), "SKIPPED");
        assert_eq!(check("required/test", "PENDING", "").outcome(), "PENDING");
        assert_eq!(check("lint", "COMPLETED", "SUCCESS").outcome(), "PASSED");
    }

    #[test]
    fn file_pages_explain_last_and_empty_states() {
        assert_eq!(
            files_page_label(2, 17),
            "File page 2 · LAST PAGE · 17 loaded · no next page"
        );
        assert_eq!(
            files_page_label(1, 0),
            "File page 1 · EMPTY PR · 0 files changed"
        );
        assert_eq!(
            files_page_label(3, 0),
            "File page 3 · EMPTY — beyond the last page · p returns"
        );
        assert_eq!(
            files_page_label(1, 100),
            "File page 1 · 100 loaded · more may follow · n/p page"
        );
    }

    #[test]
    fn compose_keeps_long_draft_caret_and_inline_target_visible_on_phone() {
        let root =
            std::env::temp_dir().join(format!("glass-dev-pr-compose-{}", std::process::id()));
        std::fs::create_dir_all(&root).unwrap();
        std::fs::write(
            root.join("Cargo.toml"),
            "[package]\nname='x'\nversion='0.1.0'\n",
        )
        .unwrap();
        let mut state = crate::tui::state::DevTuiState::open(
            &root,
            glass_browser::cli::args::TuiLayout::Mobile,
        )
        .unwrap();
        let anchor = Anchor {
            path: "src/service.py".into(),
            line: 42,
            side: "RIGHT".into(),
        };
        state.pr_review.detail = Some(Arc::new(Detail {
            repository: "owner/repo".into(),
            pull: Pull {
                number: 7,
                title: "Invoice fixes".into(),
                head_ref_oid: "a".repeat(40),
                head_ref_name: "feature".into(),
                base_ref_name: "main".into(),
                base_ref_oid: "b".repeat(40),
                url: "https://example.invalid/pr/7".into(),
                is_draft: false,
                status_check_rollup: Vec::new(),
            },
            body: String::new(),
            files: Vec::new(),
            file_page: 1,
            threads: Vec::new(),
            next_threads: None,
            checks: Vec::new(),
        }));
        state.pr_review.rows = vec![
            ("@@ -40,2 +40,2 @@".into(), None),
            (
                "+calculate_invoice_total_with_tax(rows)".into(),
                Some(anchor.clone()),
            ),
        ];
        state.pr_review.draft = Some(Draft {
            kind: Compose::Inline(anchor),
            body: (1..=12)
                .map(|line| format!("Detailed multiline feedback sentence {line}"))
                .collect::<Vec<_>>()
                .join("\n"),
            edit: None,
        });
        state.pr_review.compose_visible = true;
        let backend = ratatui::backend::TestBackend::new(42, 12);
        let mut terminal = ratatui::Terminal::new(backend).unwrap();
        terminal
            .draw(|frame| render(frame, &state, ratatui::layout::Rect::new(0, 0, 42, 12)))
            .unwrap();
        let buffer = terminal.backend().buffer().clone();
        let output = (0..12)
            .map(|row| {
                (0..42)
                    .map(|column| buffer[(column, row)].symbol())
                    .collect::<String>()
            })
            .collect::<Vec<_>>()
            .join("\n");
        assert!(output.contains("src/service.py"), "{output}");
        assert!(output.contains("42"), "{output}");
        assert!(output.contains("RIGHT"), "{output}");
        assert!(output.contains('▌'), "{output}");
        assert!(output.contains("sentence 12"), "{output}");

        state.pr_review.notice = Some(
            "development process error: Review was not sent: development conflict: PR head or state changed · refresh before publishing".into(),
        );
        terminal
            .draw(|frame| render(frame, &state, ratatui::layout::Rect::new(0, 0, 42, 12)))
            .unwrap();
        let buffer = terminal.backend().buffer();
        let output = (0..12)
            .map(|row| {
                (0..42)
                    .map(|column| buffer[(column, row)].symbol())
                    .collect::<String>()
            })
            .collect::<Vec<_>>()
            .join("\n");
        assert!(output.contains("Review not sent"), "{output}");
        assert!(
            output.contains("PR head") && output.contains("changed"),
            "{output}"
        );
        assert!(
            output.contains("sentence 12") && output.contains('▌'),
            "{output}"
        );

        state.pr_review.compose_visible = false;
        state.pr_review.draft = None;
        state.pr_review.pane = Pane::Diff;
        state.pr_review.notice = Some("Comment queued locally · 1 pending".into());
        state
            .pr_review
            .record
            .comments
            .push(super::super::pr_drafts::Inline {
                path: "src/service.py".into(),
                line: 42,
                side: "RIGHT".into(),
                body: "Keep the invoice test".into(),
            });
        terminal
            .draw(|frame| render(frame, &state, ratatui::layout::Rect::new(0, 0, 42, 12)))
            .unwrap();
        let buffer = terminal.backend().buffer();
        let output = (0..12)
            .map(|row| {
                (0..42)
                    .map(|column| buffer[(column, row)].symbol())
                    .collect::<String>()
            })
            .collect::<Vec<_>>()
            .join("\n");
        assert!(output.contains("Comment queued locally"), "{output}");
        assert!(output.contains("1 pending"), "{output}");
        assert!(output.contains("R42"), "{output}");
        assert!(output.contains("head aaaaaaaaaaaa"), "{output}");
        let (_sender, receiver) = std::sync::mpsc::channel();
        state.pr_review.pending = Some(receiver);
        terminal
            .draw(|frame| render(frame, &state, ratatui::layout::Rect::new(0, 0, 42, 12)))
            .unwrap();
        let buffer = terminal.backend().buffer();
        let output = (0..12)
            .map(|row| {
                (0..42)
                    .map(|column| buffer[(column, row)].symbol())
                    .collect::<String>()
            })
            .collect::<Vec<_>>()
            .join("\n");
        assert!(output.contains("Loading GitHub data"), "{output}");
        assert!(output.contains("R42"), "{output}");
        drop(state);
        std::fs::remove_dir_all(root).unwrap();
    }
}
