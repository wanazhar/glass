use std::collections::BTreeSet;

pub(super) struct Selection {
    pub rows: Vec<crate::git::lines::AnnotatedLine>,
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
        let rows = crate::git::lines::annotated_lines(&self.git_diff[range.clone()]);
        if rows.is_empty() || rows.len() > 8192 {
            self.status = "Line selection supports hunks with 1–8192 changed lines".into();
            return;
        }
        self.git_hunk = Some(index);
        let cursor = rows.iter().position(|row| row.changed).unwrap_or_default();
        self.git_lines = Some(Selection {
            rows,
            selected: BTreeSet::new(),
            cursor,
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
pub(super) fn row_label(
    row: &crate::git::lines::AnnotatedLine,
    cursor: bool,
    selected: bool,
) -> String {
    let location = match (row.old_line, row.new_line) {
        (Some(old), Some(new)) => format!("o{old}/n{new}"),
        (Some(old), None) => format!("o{old}"),
        (None, Some(new)) => format!("n{new}"),
        (None, None) => "··".into(),
    };
    if row.changed {
        format!(
            "{} [{}] {:>9} {}",
            if cursor { "›" } else { " " },
            if selected { "x" } else { " " },
            location,
            row.text
        )
    } else {
        format!("      {:>9} {}", location, row.text)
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
            if let Some(row) = view.rows.get(view.cursor)
                && row.changed
                && !view.selected.remove(&row.row)
            {
                view.selected.insert(row.row);
            }
        }
        KeyCode::Char('*') => {
            let changed = view.rows.iter().filter(|row| row.changed).count();
            if view.selected.len() == changed {
                view.selected.clear();
            } else {
                view.selected.extend(
                    view.rows
                        .iter()
                        .filter(|row| row.changed)
                        .map(|row| row.row),
                );
            }
        }
        KeyCode::Char('a') => state.apply_selected_git_lines(),
        _ => {}
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn line_labels_distinguish_locations_and_context() {
        let hunk = "@@ -1,4 +1,4 @@\n one\n-two\n+TWO\n end\n";
        let rows = crate::git::lines::annotated_lines(hunk);
        assert!(super::row_label(&rows[0], false, false).contains("o1/n1"));
        assert!(super::row_label(&rows[1], true, true).contains("o2"));
        assert!(super::row_label(&rows[2], true, true).contains("n2"));
        assert!(super::row_label(&rows[1], true, true).contains("[x]"));
        assert!(!super::row_label(&rows[0], false, false).contains("[x]"));
    }
}
