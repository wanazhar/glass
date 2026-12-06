//! Submodule and LFS operations with a separate immutable preview.
use crate::git::assets::{Action, LfsFile, Module, Plan, Snapshot};
use crossterm::event::{KeyCode, KeyModifiers};
use std::sync::{
    Arc,
    mpsc::{Receiver, TryRecvError},
};
#[derive(Clone, Copy, Default)]
enum Pane {
    #[default]
    Modules,
    Files,
    Patterns,
}
impl Pane {
    fn next(self) -> Self {
        match self {
            Self::Modules => Self::Files,
            Self::Files => Self::Patterns,
            Self::Patterns => Self::Modules,
        }
    }
    fn label(self) -> &'static str {
        match self {
            Self::Modules => "Submodules",
            Self::Files => "LFS objects",
            Self::Patterns => "LFS patterns",
        }
    }
}
pub(super) enum Request {
    Load,
    Prepare(Action, String),
    Apply(Arc<Plan>),
    Inspect(String),
}
pub(super) enum Response {
    Loaded(Snapshot),
    Prepared(Arc<Plan>),
    Changed(String),
    Inspected(String),
}
#[derive(Default)]
pub(super) struct View {
    pub open: bool,
    pub requested: bool,
    pending: Option<Receiver<Result<Response, String>>>,
    snapshot: Option<Snapshot>,
    pane: Pane,
    selection: usize,
    pattern: Option<(String, bool)>,
    plan: Option<Arc<Plan>>,
    notice: Option<String>,
    inspection: Option<String>,
    scroll: usize,
}
pub(super) fn execute(
    ws: &mut crate::workspace::DevelopmentWorkspace,
    request: Request,
) -> Result<Response, String> {
    let git = ws.git().ok_or("Git repository unavailable")?.clone();
    match request {
        Request::Load => git
            .assets_snapshot()
            .map(Response::Loaded)
            .map_err(|e| e.to_string()),
        Request::Prepare(action, stamp) => {
            if git.assets_snapshot().map_err(|e| e.to_string())?.stamp != stamp {
                return Err("Asset state changed. Refresh before reviewing.".into());
            }
            git.prepare_asset(action)
                .map(|plan| Response::Prepared(Arc::new(plan)))
                .map_err(|e| e.to_string())
        }
        Request::Apply(plan) => {
            if !matches!(&plan.action, Action::Download(_) | Action::FetchModule(_))
                && ws.project().buffers().any(|b| b.dirty)
            {
                return Err(
                    "Save or discard Code buffers before changing repository assets".into(),
                );
            }
            let message = git.apply_asset(&plan).map_err(|e| e.to_string())?;
            ws.project_mut()
                .reconcile_open_buffers()
                .map_err(|e| format!("{message}; buffer refresh failed: {e}"))?;
            Ok(Response::Changed(message))
        }
        Request::Inspect(path) => git
            .inspect_asset("module", &path)
            .map(Response::Inspected)
            .map_err(|e| e.to_string()),
    }
}
impl super::state::DevTuiState {
    pub(super) fn open_repository_assets(&mut self) {
        self.repository_assets.open = true;
        self.repository_assets.requested = true;
        self.repository_assets.plan = None;
        self.repository_assets.pattern = None;
        self.repository_assets.inspection = None;
    }
    fn queue_assets(&mut self, worker: &super::snapshot::SnapshotWorker, request: Request) {
        match worker.repository_assets(request) {
            Ok(rx) => self.repository_assets.pending = Some(rx),
            Err(e) => self.repository_assets.notice = Some(e),
        }
    }
    pub(super) fn poll_repository_assets(
        &mut self,
        worker: &super::snapshot::SnapshotWorker,
    ) -> bool {
        let v = &mut self.repository_assets;
        if v.requested && v.pending.is_none() {
            v.requested = false;
            self.queue_assets(worker, Request::Load);
            return true;
        }
        let Some(rx) = &v.pending else {
            return false;
        };
        let result = match rx.try_recv() {
            Ok(r) => r,
            Err(TryRecvError::Empty) => return false,
            Err(_) => Err("Repository asset worker stopped".into()),
        };
        v.pending = None;
        match result {
            Ok(Response::Loaded(s)) => v.snapshot = Some(s),
            Ok(Response::Prepared(p)) => {
                v.plan = Some(p);
                v.notice = None;
            }
            Ok(Response::Changed(message)) => {
                v.plan = None;
                v.pattern = None;
                v.notice = Some(message);
                v.requested = true;
            }
            Ok(Response::Inspected(text)) => {
                v.inspection = Some(text);
                v.scroll = 0;
            }
            Err(e) => {
                v.notice = Some(e);
                v.plan = None;
            }
        }
        true
    }
}
pub(super) fn key(
    state: &mut super::state::DevTuiState,
    worker: &super::snapshot::SnapshotWorker,
    code: KeyCode,
    mods: KeyModifiers,
) {
    let v = &mut state.repository_assets;
    if v.pending.is_some() {
        return;
    }
    if let Some(plan) = v.plan.clone() {
        match code {
            KeyCode::Esc | KeyCode::Char('n') => v.plan = None,
            KeyCode::Char('y') => state.queue_assets(worker, Request::Apply(plan)),
            KeyCode::PageDown | KeyCode::Down => v.scroll = v.scroll.saturating_add(5),
            KeyCode::PageUp | KeyCode::Up => v.scroll = v.scroll.saturating_sub(5),
            _ => {}
        }
        return;
    }
    if v.inspection.is_some() {
        match code {
            KeyCode::Esc => v.inspection = None,
            KeyCode::PageDown | KeyCode::Down | KeyCode::Char('j') => {
                v.scroll = v.scroll.saturating_add(5)
            }
            KeyCode::PageUp | KeyCode::Up | KeyCode::Char('k') => {
                v.scroll = v.scroll.saturating_sub(5)
            }
            _ => {}
        }
        return;
    }
    let Some(snapshot) = &v.snapshot else {
        if code == KeyCode::Esc {
            v.open = false;
        }
        return;
    };
    let mut action = None;
    if let Some((pattern, remove)) = &mut v.pattern {
        match code {
            KeyCode::Esc => v.pattern = None,
            KeyCode::Char('u') if mods == KeyModifiers::CONTROL => pattern.clear(),
            KeyCode::Backspace => {
                pattern.pop();
            }
            KeyCode::Char(c)
                if !c.is_control()
                    && (mods.is_empty() || mods == KeyModifiers::SHIFT)
                    && pattern.len() + c.len_utf8() <= 512 =>
            {
                pattern.push(c)
            }
            KeyCode::Enter => action = Some(Action::Track(pattern.clone(), *remove)),
            _ => {}
        }
    } else {
        match code {
            KeyCode::Esc => v.open = false,
            KeyCode::Tab => {
                v.pane = v.pane.next();
                v.selection = 0;
            }
            KeyCode::Char('r') => v.requested = true,
            KeyCode::Up | KeyCode::Char('k') => v.selection = v.selection.saturating_sub(1),
            KeyCode::Down | KeyCode::Char('j') => {
                let count = match v.pane {
                    Pane::Modules => snapshot.modules.len(),
                    Pane::Files => snapshot.files.len(),
                    Pane::Patterns => snapshot.patterns.lines().count(),
                };
                v.selection = (v.selection + 1).min(count.saturating_sub(1));
            }
            KeyCode::Enter if matches!(v.pane, Pane::Modules) => {
                if let Some(m) = snapshot.modules.get(v.selection) {
                    let request = Request::Inspect(m.path.clone());
                    state.queue_assets(worker, request);
                }
                return;
            }
            KeyCode::Char('u') if matches!(v.pane, Pane::Modules) => {
                if let Some(m) = snapshot.modules.get(v.selection) {
                    action = Some(if m.head.is_some() {
                        Action::Checkout(m.path.clone())
                    } else {
                        Action::Initialize(m.path.clone())
                    });
                }
            }
            KeyCode::Char('f') => {
                action = match v.pane {
                    Pane::Modules => snapshot
                        .modules
                        .get(v.selection)
                        .map(|m| Action::FetchModule(m.path.clone())),
                    Pane::Files => snapshot
                        .files
                        .get(v.selection)
                        .map(|f| Action::Download(f.path.clone())),
                    _ => None,
                };
            }
            KeyCode::Char('c') if matches!(v.pane, Pane::Files) => {
                action = snapshot
                    .files
                    .get(v.selection)
                    .map(|f| Action::CheckoutLfs(f.path.clone()))
            }
            KeyCode::Char('n' | 'e') if matches!(v.pane, Pane::Patterns) => {
                v.pattern = Some((String::new(), code == KeyCode::Char('e')))
            }
            _ => {}
        }
    }
    if let Some(action) = action {
        let stamp = state
            .repository_assets
            .snapshot
            .as_ref()
            .unwrap()
            .stamp
            .clone();
        state.repository_assets.scroll = 0;
        state.queue_assets(worker, Request::Prepare(action, stamp));
    }
}
pub(super) fn paste(state: &mut super::state::DevTuiState, text: &str) {
    let v = &mut state.repository_assets;
    if v.pending.is_none()
        && v.plan.is_none()
        && let Some((value, _)) = &mut v.pattern
    {
        for c in text.chars().filter(|c| !c.is_control()) {
            if value.len() + c.len_utf8() <= 512 {
                value.push(c);
            }
        }
    }
}
fn module_row(module: &Module) -> String {
    let recorded = &module.index[..12.min(module.index.len())];
    let (state, detail) = match &module.head {
        None => (
            "NOT INITIALIZED".to_string(),
            "no checked-out HEAD".to_string(),
        ),
        Some(head) if *head != module.index => (
            "MISMATCH".to_string(),
            format!(
                "recorded {} != HEAD {}",
                recorded,
                &head[..12.min(head.len())]
            ),
        ),
        Some(head) => (
            "in sync".to_string(),
            format!("HEAD {}", &head[..12.min(head.len())]),
        ),
    };
    format!(
        "{state} · {} · {detail}{}",
        module.path,
        if module.dirty { " · modified" } else { "" }
    )
}

fn lfs_row(file: &LfsFile) -> String {
    let object = if file.downloaded {
        "object local"
    } else {
        "OBJECT MISSING"
    };
    let checkout = if !file.downloaded {
        "download needed"
    } else if file.checkout {
        "checked out"
    } else {
        "AWAITING CHECKOUT"
    };
    format!(
        "{object} · {checkout} · {} · {}",
        &file.oid[..12.min(file.oid.len())],
        file.path
    )
}

pub(super) fn render(
    frame: &mut ratatui::Frame<'_>,
    state: &super::state::DevTuiState,
    area: ratatui::layout::Rect,
) {
    let v = &state.repository_assets;
    let mut body = vec![format!(
        "Submodules · LFS objects · LFS patterns    [{}]",
        v.pane.label()
    )];
    let mut footer = vec!["Tab section · j/k select · r refresh · Esc close".into()];
    let mut scroll = 0;
    if let Some(plan) = &v.plan {
        body.extend(plan.description.lines().map(str::to_owned));
        scroll = v.scroll;
        footer = vec![
            "Apply this repository asset action? y confirm · n/Esc cancel · PgUp/PgDn review"
                .into(),
        ];
    } else if let Some(inspection) = &v.inspection {
        body = inspection.lines().map(str::to_owned).collect();
        scroll = v.scroll;
        footer = vec!["j/k or PgUp/PgDn scroll · Esc return".into()];
    } else if let Some((pattern, remove)) = &v.pattern {
        body.push(format!(
            "{} LFS pattern: {pattern}",
            if *remove { "Untrack" } else { "Track" }
        ));
        footer = vec!["Enter preview .gitattributes · Ctrl-U clear · Esc cancel".into()];
    } else if let Some(s) = &v.snapshot {
        let rows: Vec<String> = match v.pane {
            Pane::Modules => {
                footer=vec!["Enter nested changes · u initialize/checkout recorded commit · f fetch origin · Tab · Esc".into()];
                s.modules.iter().map(module_row).collect()
            }
            Pane::Files => {
                footer=vec!["f download selected object from origin · c checkout local object · Tab · r refresh · Esc".into()];
                s.files.iter().map(lfs_row).collect()
            }
            Pane::Patterns => {
                footer = vec!["n track pattern · e untrack pattern · Tab · r refresh · Esc".into()];
                s.patterns.lines().map(str::to_owned).collect()
            }
        };
        if rows.is_empty() {
            body.push("No entries in this section".into());
        }
        let available = usize::from(area.height).saturating_sub(10).max(1);
        for (i, row) in rows
            .iter()
            .enumerate()
            .skip(v.selection.saturating_sub(available - 1))
            .take(available)
        {
            body.push(format!(
                "{} {row}",
                if i == v.selection { "›" } else { " " }
            ));
        }
        if !matches!(v.pane, Pane::Modules)
            && let Some(e) = &s.lfs_error
        {
            body.push(format!("Git LFS unavailable: {e}"));
        }
    }
    if v.pending.is_some() {
        footer.insert(0, "Loading repository assets…".into());
    }
    if let Some(e) = &v.notice {
        footer.insert(0, e.clone());
    }
    super::repository_manager::draw(
        frame,
        area,
        " SUBMODULES AND GIT LFS ",
        body,
        footer,
        scroll,
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn narrow_asset_rows_lead_with_explicit_object_and_checkout_state() {
        let missing = LfsFile {
            path: "assets/video/very/long/path/invoice-demo.mp4".into(),
            oid: "a".repeat(64),
            downloaded: false,
            checkout: false,
        };
        let waiting = LfsFile {
            path: missing.path.clone(),
            oid: "b".repeat(64),
            downloaded: true,
            checkout: false,
        };
        let missing_row = glass_tui::text::clip(&lfs_row(&missing), 40);
        let waiting_row = glass_tui::text::clip(&lfs_row(&waiting), 40);
        assert!(missing_row.contains("OBJECT MISSING"), "{missing_row}");
        assert!(missing_row.contains("download needed"), "{missing_row}");
        assert!(waiting_row.contains("object local"), "{waiting_row}");
        assert!(waiting_row.contains("AWAITING CHECKOUT"), "{waiting_row}");
    }

    #[test]
    fn submodule_rows_make_recorded_head_mismatch_explicit() {
        let module = Module {
            path: "vendor/service".into(),
            index: "a".repeat(40),
            head: Some("b".repeat(40)),
            dirty: true,
            url: String::new(),
        };
        let row = module_row(&module);
        assert!(row.starts_with("MISMATCH"), "{row}");
        assert!(
            row.contains("recorded aaaaaaaaaaaa != HEAD bbbbbbbbbbbb"),
            "{row}"
        );
        assert!(row.contains("modified"), "{row}");
    }
}
