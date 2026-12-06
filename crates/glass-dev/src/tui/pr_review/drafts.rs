//! Durable local review editing and head-aware refresh reconciliation.
use super::*;
#[derive(Clone)]
pub(super) enum Deletion {
    Comment(usize),
    Saved(String),
    Composer,
}
impl View {
    pub(super) fn save_current(&mut self) -> Result<(), String> {
        if self.record.head.is_empty() {
            return Ok(());
        }
        self.record.composing = self.draft.clone();
        self.store
            .as_mut()
            .ok_or("PR draft storage is unavailable")?
            .put(&self.record)
    }
    pub(super) fn begin_draft(&mut self, kind: Compose, body: String, edit: Option<usize>) {
        if let Some(draft) = &mut self.draft {
            let reviews = matches!(
                (&draft.kind, &kind),
                (Compose::Review(_), Compose::Review(_))
            );
            if draft.kind != kind && !draft.body.is_empty() && !reviews {
                self.notice=Some("Resume the existing draft with E, or discard it with Z before starting another.".into());
                return;
            }
            if draft.kind == kind || reviews {
                draft.kind = kind;
                self.compose_visible = true;
                self.review_scroll = 0;
                self.notice = None;
                return;
            }
        }
        self.draft = Some(Draft { kind, body, edit });
        self.compose_visible = true;
        self.review_scroll = 0;
        self.notice = None;
    }
    pub(super) fn saved_records(&self) -> Vec<&Record> {
        self.store
            .as_ref()
            .into_iter()
            .flat_map(|s| s.records.values())
            .filter(|r| {
                self.detail
                    .as_ref()
                    .is_some_and(|d| r.repository == d.repository && r.number == d.pull.number)
            })
            .collect()
    }
    pub(super) fn replace_detail(
        &mut self,
        detail: Arc<Detail>,
        after: Option<String>,
    ) -> Result<(), String> {
        self.save_current()?;
        let compose_visible = self.compose_visible;
        let old = self.detail.as_ref();
        let same = old.is_some_and(|old| {
            old.repository == detail.repository
                && old.pull.number == detail.pull.number
                && old.pull.head_ref_oid == detail.pull.head_ref_oid
                && old.pull.base_ref_oid == detail.pull.base_ref_oid
        });
        let file = old
            .and_then(|d| {
                d.files.get(if self.pane == Pane::Files {
                    self.selection
                } else {
                    self.file_selection
                })
            })
            .map(|f| f.path.clone());
        let thread = old
            .and_then(|d| {
                d.threads.get(if self.pane == Pane::Threads {
                    self.selection
                } else {
                    self.thread_selection
                })
            })
            .map(|t| t.id.clone());
        let anchor = self.rows.get(self.selection).and_then(|r| r.1.clone());
        let record = Record {
            repository: detail.repository.clone(),
            number: detail.pull.number,
            head: detail.pull.head_ref_oid.clone(),
            base: detail.pull.base_ref_oid.clone(),
            ..Record::default()
        };
        self.record = self
            .store
            .as_ref()
            .and_then(|s| s.records.get(&record.key()))
            .cloned()
            .unwrap_or(record);
        self.draft = self.record.composing.clone();
        self.compose_visible = self.draft.is_some() && (!same || compose_visible);
        self.review_scroll = 0;
        self.file_selection = file
            .and_then(|p| detail.files.iter().position(|f| f.path == p))
            .unwrap_or(0);
        self.thread_selection = thread
            .as_ref()
            .and_then(|id| detail.threads.iter().position(|t| &t.id == id))
            .unwrap_or(0);
        self.thread_cursor = after;
        if let Some(history) = self.next_history.take() {
            self.previous_cursors = history;
        }
        match self.pane {
            Pane::Files => self.selection = self.file_selection,
            Pane::Threads => self.selection = self.thread_selection,
            Pane::Discussion
                if thread
                    .as_ref()
                    .is_none_or(|id| !detail.threads.iter().any(|t| &t.id == id)) =>
            {
                self.pane = Pane::Threads;
                self.selection = self.thread_selection;
            }
            Pane::Diff if same && !self.thread_diff => {
                if let Some(file) = detail.files.get(self.file_selection) {
                    self.diff_title = file.path.clone();
                    self.rows = file
                        .patch
                        .as_ref()
                        .map_or_else(Vec::new, |p| service::anchors(&file.path, p));
                    self.selection = anchor
                        .and_then(|anchor| {
                            self.rows.iter().position(|r| r.1.as_ref() == Some(&anchor))
                        })
                        .unwrap_or(0);
                }
            }
            Pane::Diff => {
                self.pane = if self.thread_diff {
                    Pane::Threads
                } else {
                    Pane::Files
                };
                self.selection = if self.thread_diff {
                    self.thread_selection
                } else {
                    self.file_selection
                };
            }
            _ => {}
        }
        self.saved_text = None;
        self.detail = Some(detail);
        Ok(())
    }
}
impl super::super::state::DevTuiState {
    pub(crate) fn persist_pr_review(&mut self) -> bool {
        match self.pr_review.save_current() {
            Ok(()) => {
                if let Some(error) = self.pr_review.store.as_mut().and_then(|s| s.error()) {
                    self.pr_review.notice = Some(format!("PR draft save failed: {error}"));
                    return false;
                }
                true
            }
            Err(e) => {
                self.pr_review.notice = Some(format!("PR draft not saved: {e}"));
                false
            }
        }
    }
    pub(crate) fn flush_pr_review_drafts(&mut self) -> bool {
        if !self.persist_pr_review() {
            return false;
        }
        if let Some(store) = &mut self.pr_review.store
            && let Err(e) = store.flush()
        {
            self.pr_review.notice = Some(format!("PR draft not saved: {e}"));
            return false;
        }
        true
    }
}
pub(super) fn confirm(
    state: &mut super::super::state::DevTuiState,
    worker: &super::super::snapshot::SnapshotWorker,
    code: KeyCode,
) {
    let v = &mut state.pr_review;
    if let Some(deletion) = v.deletion.clone() {
        match code {
            KeyCode::Esc | KeyCode::Char('n') => v.deletion = None,
            KeyCode::Char('y') => {
                match deletion {
                    Deletion::Comment(index) => {
                        if index < v.record.comments.len() {
                            v.record.comments.remove(index);
                            if let Some(d) = &mut v.draft
                                && let Some(edit) = d.edit
                            {
                                d.edit = if edit == index {
                                    None
                                } else {
                                    Some(edit.saturating_sub(usize::from(edit > index)))
                                };
                            }
                        }
                    }
                    Deletion::Saved(key) => {
                        if let Some(store) = &mut v.store
                            && let Err(e) = store.remove(&key)
                        {
                            v.notice = Some(e);
                            return;
                        }
                        if key == v.record.key() {
                            v.record.comments.clear();
                            v.draft = None;
                            v.compose_visible = false;
                            v.record.delivery = Delivery::Draft;
                        }
                    }
                    Deletion::Composer => {
                        v.draft = None;
                        v.compose_visible = false;
                    }
                }
                v.deletion = None;
                v.selection = v.selection.saturating_sub(1);
                v.notice = Some("Saved draft content removed".into());
            }
            _ => {}
        }
        return;
    }
    let Some(action) = v.confirmation.clone() else {
        return;
    };
    match code {
        KeyCode::Esc | KeyCode::Char('n') => v.confirmation = None,
        KeyCode::PageDown | KeyCode::Down => v.review_scroll = v.review_scroll.saturating_add(5),
        KeyCode::PageUp | KeyCode::Up => v.review_scroll = v.review_scroll.saturating_sub(5),
        KeyCode::Char('y') => {
            if let Write::Comment { anchor, body } = &action {
                let item = super::super::pr_drafts::Inline {
                    path: anchor.path.clone(),
                    line: anchor.line,
                    side: anchor.side.clone(),
                    body: body.clone(),
                };
                if let Some(index) = v.draft.as_ref().and_then(|d| d.edit) {
                    if let Some(current) = v.record.comments.get_mut(index) {
                        *current = item;
                    } else {
                        v.notice = Some("Pending comment changed. Reopen the draft review.".into());
                        return;
                    }
                } else if v.record.comments.len() < 100 {
                    v.record.comments.push(item);
                } else {
                    v.notice = Some("Draft reviews support up to 100 inline comments".into());
                    return;
                }
                v.draft = None;
                v.compose_visible = false;
                v.record.composing = None;
                v.confirmation = None;
                v.notice = Some(format!(
                    "Comment queued locally · {} pending · C/A/X submits the review",
                    v.record.comments.len()
                ));
                return;
            }
            if matches!(&action, Write::BatchReview { .. } | Write::Reply { .. }) {
                v.record.delivery = Delivery::Submitting;
                if !state.flush_pr_review_drafts() {
                    state.pr_review.record.delivery = Delivery::Draft;
                    return;
                }
            }
            let v = &mut state.pr_review;
            v.confirmation = None;
            if let Some(detail) = v.detail.clone() {
                state.queue_pr_review(worker, Request::Publish(detail, action));
            }
        }
        _ => {}
    }
}
pub(super) fn deletion_label(v: &View) -> String {
    match &v.deletion {
        Some(Deletion::Comment(i)) => format!(
            "Remove pending inline comment {} from this local review?",
            i + 1
        ),
        Some(Deletion::Saved(key)) => format!("Delete saved local review {key}?"),
        Some(Deletion::Composer) => "Discard the saved composer draft?".into(),
        None => String::new(),
    }
}
pub(super) fn handle(state: &mut super::super::state::DevTuiState, code: KeyCode) -> bool {
    let v = &mut state.pr_review;
    if v.saved_text.is_some() {
        match code {
            KeyCode::Esc => {
                v.saved_text = None;
                v.selection = 0;
            }
            KeyCode::Down | KeyCode::Char('j') | KeyCode::PageDown => {
                v.selection = v.selection.saturating_add(5)
            }
            KeyCode::Up | KeyCode::Char('k') | KeyCode::PageUp => {
                v.selection = v.selection.saturating_sub(5)
            }
            _ => {}
        }
        return true;
    }
    match code {
        KeyCode::Char('v') => {
            v.pane = Pane::Drafts;
            v.selection = 0;
            return true;
        }
        KeyCode::Char('D') => {
            v.pane = Pane::Saved;
            v.selection = 0;
            return true;
        }
        KeyCode::Char('E') => {
            if v.draft.is_some() {
                v.compose_visible = true;
                v.review_scroll = 0;
            } else {
                v.notice = Some("No composer draft is parked for this PR head".into());
            }
            return true;
        }
        KeyCode::Char('Z') if v.draft.is_some() => {
            v.deletion = Some(Deletion::Composer);
            return true;
        }
        _ => {}
    }
    match v.pane {
        Pane::Drafts => {
            match code {
                KeyCode::Char('d') if v.selection < v.record.comments.len() => {
                    v.deletion = Some(Deletion::Comment(v.selection))
                }
                KeyCode::Enter | KeyCode::Char('e') => {
                    if let Some(c) = v.record.comments.get(v.selection).cloned() {
                        v.begin_draft(
                            Compose::Inline(Anchor {
                                path: c.path,
                                line: c.line,
                                side: c.side,
                            }),
                            c.body,
                            Some(v.selection),
                        );
                    }
                }
                _ => return false,
            }
            true
        }
        Pane::Saved => {
            match code {
                KeyCode::Char('d') => {
                    if let Some(record) = v.saved_records().get(v.selection) {
                        v.deletion = Some(Deletion::Saved(record.key()));
                    }
                }
                KeyCode::Enter => {
                    if let Some(record) = v.saved_records().get(v.selection) {
                        let r = (*record).clone();
                        let mut text=vec![format!("Saved review at head {} · base {}",r.head,r.base),"This view preserves the original locations. Re-anchor comments against the current diff before publishing them on another head.".into()];
                        if let Some(d) = r.composing {
                            text.push(d.body);
                        }
                        for c in r.comments {
                            text.push(format!("{}:{} {}\n{}", c.path, c.line, c.side, c.body));
                        }
                        v.saved_text = Some(text.join("\n\n"));
                        v.selection = 0;
                    }
                }
                _ => return false,
            }
            true
        }
        _ => false,
    }
}
pub(super) fn delivery_label(delivery: Delivery) -> &'static str {
    match delivery {
        Delivery::Draft => "LOCAL DRAFT",
        Delivery::Submitting => "SUBMITTING",
        Delivery::Uncertain => "UNCERTAIN — CHECK PR BEFORE RETRY",
    }
}
pub(super) fn render(v: &View, body: &mut Vec<String>, footer: &mut Vec<String>) {
    if let Some(text) = &v.saved_text {
        body.extend(text.lines().map(str::to_owned));
        *footer = vec!["PgUp/PgDn scroll · Esc saved drafts".into()];
        return;
    }
    if v.pane == Pane::Drafts {
        body.push(format!(
            "[{}] {} pending inline comments",
            delivery_label(v.record.delivery),
            v.record.comments.len()
        ));
        for (i, c) in v
            .record
            .comments
            .iter()
            .enumerate()
            .skip(v.selection.saturating_sub(8))
            .take(9)
        {
            body.push(format!(
                "{} {}:{} {} · {}",
                if i == v.selection { "›" } else { " " },
                c.path,
                c.line,
                c.side,
                c.body.lines().next().unwrap_or_default()
            ));
        }
        *footer=vec!["j/k select · Enter/e edit · d remove · C comment / A approve / X request changes · Esc back".into()];
    } else {
        let records = v.saved_records();
        body.push(format!("{} saved drafts for this PR", records.len()));
        for (i, r) in records
            .iter()
            .enumerate()
            .skip(v.selection.saturating_sub(8))
            .take(9)
        {
            body.push(format!(
                "{} head {} · base {} · {} comments{}",
                if i == v.selection { "›" } else { " " },
                &r.head[..12.min(r.head.len())],
                &r.base[..12.min(r.base.len())],
                r.comments.len(),
                match r.delivery {
                    Delivery::Draft => " · local",
                    Delivery::Submitting => " · submitting",
                    Delivery::Uncertain => " · UNCERTAIN check PR",
                }
            ));
        }
        *footer =
            vec!["j/k select · Enter read original draft · d delete local draft · Esc back".into()];
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn delivery_states_are_plain_text_at_phone_width() {
        assert_eq!(delivery_label(Delivery::Draft), "LOCAL DRAFT");
        assert_eq!(delivery_label(Delivery::Submitting), "SUBMITTING");
        assert_eq!(
            delivery_label(Delivery::Uncertain),
            "UNCERTAIN — CHECK PR BEFORE RETRY"
        );
    }
    #[test]
    fn refresh_keeps_selected_file_thread_and_original_head_drafts() {
        let dir =
            std::env::temp_dir().join(crate::thread_store::random_id("review-refresh").unwrap());
        std::fs::create_dir(&dir).unwrap();
        let pull = |head: &str| {
            serde_json::from_value(serde_json::json!({"number":7,"title":"title","headRefOid":head.repeat(40),"baseRefOid":"c".repeat(40),"headRefName":"topic","baseRefName":"main","url":"https://github.com/o/r/pull/7"})).unwrap()
        };
        let detail = |head: &str| {
            Arc::new(Detail {
                repository: "o/r".into(),
                pull: pull(head),
                body: String::new(),
                files: vec![
                    service::File {
                        path: "a".into(),
                        status: "modified".into(),
                        patch: None,
                    },
                    service::File {
                        path: "b".into(),
                        status: "modified".into(),
                        patch: None,
                    },
                ],
                file_page: 1,
                threads: Vec::new(),
                next_threads: None,
                checks: Vec::new(),
            })
        };
        let mut view = View {
            store: Some(super::super::super::pr_drafts::Store::new(
                dir.join("drafts.json"),
                Default::default(),
            )),
            pane: Pane::Files,
            ..View::default()
        };
        view.replace_detail(detail("a"), None).unwrap();
        view.selection = 1;
        view.begin_draft(Compose::Review("COMMENT".into()), "keep me".into(), None);
        view.compose_visible = false;
        view.replace_detail(detail("a"), None).unwrap();
        assert_eq!(view.selection, 1);
        assert!(!view.compose_visible);
        assert_eq!(view.draft.as_ref().unwrap().body, "keep me");
        let key = view.record.key();
        view.replace_detail(detail("b"), None).unwrap();
        assert!(view.draft.is_none());
        assert_eq!(
            view.store.as_ref().unwrap().records[&key]
                .composing
                .as_ref()
                .unwrap()
                .body,
            "keep me"
        );
        drop(view);
        std::fs::remove_dir_all(dir).unwrap();
    }
}
