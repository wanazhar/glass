//! Source-focused file lists with an explicit session-local reveal toggle.
use super::state::DevTuiState;
#[derive(Default)]
pub(super) struct View {
    pub show_ignored: bool,
    source: Vec<String>,
    ignored: Vec<String>,
}
pub(super) fn read(workspace: &crate::DevelopmentWorkspace) -> (Vec<String>, Vec<String>) {
    let all: Vec<_> = workspace
        .project()
        .list_files()
        .unwrap_or_default()
        .into_iter()
        .filter(|e| matches!(e.kind, crate::development::FileKind::File))
        .map(|e| e.path)
        .collect();
    let source = workspace
        .git()
        .and_then(|git| git.editor_source_paths().ok())
        .unwrap_or_else(|| {
            all.iter()
                .filter(|p| !crate::git::generated_editor_path(p))
                .take(512)
                .cloned()
                .collect()
        });
    let selected: std::collections::BTreeSet<_> = source.iter().map(String::as_str).collect();
    let ignored = all
        .into_iter()
        .filter(|p| !selected.contains(p.as_str()))
        .take(512)
        .collect();
    (source, ignored)
}
impl DevTuiState {
    pub(super) fn replace_browser_files(&mut self, source: Vec<String>, ignored: Vec<String>) {
        self.file_browser.source = source;
        self.file_browser.ignored = ignored;
        self.project_browser_files();
    }
    fn project_browser_files(&mut self) {
        let selected = self.files.get(self.selected_file).cloned();
        self.files = self.file_browser.source.clone();
        if self.file_browser.show_ignored {
            self.files.extend(self.file_browser.ignored.iter().cloned());
        }
        self.files.sort();
        self.files.dedup();
        self.selected_file = selected
            .as_ref()
            .and_then(|path| self.files.iter().position(|p| p == path))
            .unwrap_or_else(|| self.selected_file.min(self.files.len().saturating_sub(1)));
    }
    pub(super) fn toggle_ignored_files(&mut self) -> String {
        self.file_browser.show_ignored = !self.file_browser.show_ignored;
        self.project_browser_files();
        format!(
            "Ignored files {} · source selection retained when available",
            if self.file_browser.show_ignored {
                "visible"
            } else {
                "hidden"
            }
        )
    }
}
