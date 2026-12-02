use std::sync::mpsc::Receiver;

use crate::git::GitHistory;

#[derive(Default)]
pub(super) struct HistoryBrowser {
    pub open: bool,
    pub filter: String,
    pub branch_pane: bool,
    pub branch: usize,
    pub selection: usize,
    pub tip: Option<String>,
    pub origin: Option<super::state::DevSurface>,
    pub path: Option<String>,
    pub data: Option<GitHistory>,
    pub pending: Option<Receiver<Result<GitHistory, String>>>,
    pub error: Option<String>,
}

impl HistoryBrowser {
    pub fn commit_indices(&self) -> Vec<usize> {
        let filter = self.filter.to_lowercase();
        self.data.as_ref().map_or_else(Vec::new, |data| {
            data.commits
                .iter()
                .enumerate()
                .filter(|(_, commit)| {
                    commit.subject.to_lowercase().contains(&filter)
                        || commit.id.starts_with(&filter)
                })
                .map(|(index, _)| index)
                .collect()
        })
    }

    pub fn move_selection(&mut self, delta: isize) {
        if self.branch_pane {
            let count = self.data.as_ref().map_or(0, |data| data.branches.len());
            self.branch = self.branch.saturating_add_signed(delta).min(count);
        } else {
            self.selection = self
                .selection
                .saturating_add_signed(delta)
                .min(self.commit_indices().len().saturating_sub(1));
        }
    }
}
