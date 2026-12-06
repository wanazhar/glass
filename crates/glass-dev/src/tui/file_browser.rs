//! Source-focused file lists with an explicit session-local reveal toggle.
use super::state::DevTuiState;
use std::collections::BTreeSet;

#[derive(Default)]
pub(super) struct View {
    pub show_ignored: bool,
    pub(super) collapsed_dirs: BTreeSet<String>,
    source: Vec<String>,
    ignored: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum FileTreeRow {
    Directory {
        path: String,
        depth: usize,
        file_count: usize,
        expanded: bool,
        contains_selection: bool,
    },
    File {
        index: usize,
        path: String,
        depth: usize,
    },
}

fn parent_dirs(path: &str) -> Vec<String> {
    let mut parents = Vec::new();
    let mut parts = path.split('/').collect::<Vec<_>>();
    parts.pop();
    let mut current = String::new();
    for part in parts {
        if !current.is_empty() {
            current.push('/');
        }
        current.push_str(part);
        parents.push(current.clone());
    }
    parents
}

pub(super) fn file_tree_rows(
    files: &[String],
    collapsed: &BTreeSet<String>,
    selected: usize,
) -> Vec<FileTreeRow> {
    let selected_path = files.get(selected).map(String::as_str);
    let mut counts = std::collections::BTreeMap::<String, usize>::new();
    for path in files {
        for parent in parent_dirs(path) {
            *counts.entry(parent).or_insert(0) += 1;
        }
    }
    let mut emitted = BTreeSet::new();
    let mut rows = Vec::new();
    for (index, path) in files.iter().enumerate() {
        let parents = parent_dirs(path);
        let mut hidden = false;
        for (depth, directory) in parents.iter().enumerate() {
            if hidden {
                break;
            }
            let expanded = !collapsed.contains(directory);
            if emitted.insert(directory.clone()) {
                rows.push(FileTreeRow::Directory {
                    path: directory.clone(),
                    depth,
                    file_count: counts.get(directory).copied().unwrap_or(0),
                    expanded,
                    contains_selection: selected_path.is_some_and(|selected| {
                        selected == directory || selected.starts_with(&format!("{directory}/"))
                    }),
                });
            }
            if !expanded {
                hidden = true;
            }
        }
        if !hidden {
            rows.push(FileTreeRow::File {
                index,
                path: path.clone(),
                depth: parents.len(),
            });
        }
    }
    rows
}

pub(super) fn visible_file_indices(
    files: &[String],
    collapsed: &BTreeSet<String>,
    selected: usize,
) -> Vec<usize> {
    file_tree_rows(files, collapsed, selected)
        .into_iter()
        .filter_map(|row| match row {
            FileTreeRow::File { index, .. } => Some(index),
            FileTreeRow::Directory { .. } => None,
        })
        .collect()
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
    pub(super) fn collapse_selected_file_directory(&mut self) -> String {
        let Some(path) = self.files.get(self.selected_file).cloned() else {
            return "No project file selected".into();
        };
        let Some(parent) = parent_dirs(&path).last().cloned() else {
            return "Top-level files have no directory to collapse".into();
        };
        self.file_browser.collapsed_dirs.insert(parent.clone());
        format!("Collapsed {parent} · l/Right expands · selection retained")
    }

    pub(super) fn expand_file_directory(&mut self) -> String {
        let selected = self.files.get(self.selected_file).cloned();
        let target = selected
            .as_deref()
            .map(parent_dirs)
            .unwrap_or_default()
            .into_iter()
            .rev()
            .find(|directory| self.file_browser.collapsed_dirs.contains(directory))
            .or_else(|| self.file_browser.collapsed_dirs.iter().next().cloned());
        let Some(directory) = target else {
            return "No collapsed file directory".into();
        };
        self.file_browser.collapsed_dirs.remove(&directory);
        format!("Expanded {directory} · source selection retained")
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
