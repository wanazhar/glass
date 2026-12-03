use std::collections::BTreeSet;

pub(super) struct Selection {
    pub rows: Vec<(usize, String)>,
    pub selected: BTreeSet<usize>,
    pub cursor: usize,
}
impl super::state::DevTuiState {
    pub(super) fn open_git_lines(&mut self) {
        if !self.git_diff_open
            || self.git_diff_path.as_deref()
                != self.selected_git_entry().map(|entry| entry.path.as_str())
        {
            self.status = "Open the selected file diff before choosing lines".into();
            return;
        }
        let hunks = crate::git::git_hunks(&self.git_diff);
        let index = self.git_hunk.unwrap_or(0);
        let Some(range) = hunks.get(index) else {
            self.status = "Load a tracked text diff and choose a hunk first".into();
            return;
        };
        let rows = crate::git::lines::changed_lines(&self.git_diff[range.clone()]);
        if rows.is_empty() || rows.len() > 8192 {
            self.status = "Line selection supports hunks with 1–8192 changed lines".into();
            return;
        }
        self.git_hunk = Some(index);
        self.git_lines = Some(Selection {
            rows,
            selected: BTreeSet::new(),
            cursor: 0,
        });
    }
    pub(super) fn apply_selected_git_lines(&mut self) {
        let Some(view) = &self.git_lines else { return };
        if view.selected.is_empty() {
            self.status = "Space selects changed lines · a applies the selection".into();
            return;
        }
        let Some(index) = self.git_hunk else { return };
        let Some(path) = self.git_diff_path.clone().filter(|path| {
            self.selected_git_entry()
                .is_some_and(|entry| &entry.path == path)
        }) else {
            return;
        };
        let lines: Vec<_> = view.selected.iter().copied().collect();
        let staged = self.git_diff_is_staged();
        let tool = if staged {
            "glass.git.unstage"
        } else {
            "glass.git.stage"
        };
        let args = serde_json::json!({"paths": [path], "hunk": {"index":index, "diff":crate::git::diff_fingerprint(&self.git_diff), "lines":lines}});
        match self.tool_request(tool, args, true) {
            Ok((call, context)) => {
                self.git_lines = None;
                let _ = self.queue_or_confirm(
                    call,
                    context,
                    format!(
                        "{} {} selected changed lines in {path}",
                        if staged { "Unstage" } else { "Stage" },
                        lines.len()
                    ),
                );
            }
            Err(error) => self.status = error,
        }
    }
}
pub(super) fn handle_key(state: &mut super::state::DevTuiState, key: crossterm::event::KeyCode) {
    use crossterm::event::KeyCode;
    let Some(view) = &mut state.git_lines else {
        return;
    };
    match key {
        KeyCode::Esc | KeyCode::Char('q') => state.git_lines = None,
        KeyCode::Up | KeyCode::Char('k') => view.cursor = view.cursor.saturating_sub(1),
        KeyCode::Down | KeyCode::Char('j') => {
            view.cursor = (view.cursor + 1).min(view.rows.len().saturating_sub(1))
        }
        KeyCode::Char(' ') | KeyCode::Enter => {
            if let Some((row, _)) = view.rows.get(view.cursor)
                && !view.selected.remove(row)
            {
                view.selected.insert(*row);
            }
        }
        KeyCode::Char('*') => {
            if view.selected.len() == view.rows.len() {
                view.selected.clear();
            } else {
                view.selected.extend(view.rows.iter().map(|(row, _)| row));
            }
        }
        KeyCode::Char('a') => state.apply_selected_git_lines(),
        _ => {}
    }
}
