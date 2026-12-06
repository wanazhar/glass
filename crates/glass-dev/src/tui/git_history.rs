use std::sync::mpsc::Receiver;

use crate::git::{GitBranchComparison, GitHistory, GitStash};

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
    pub notice: Option<String>,
    pub comparison_base: Option<String>,
    pub comparison: Option<BranchReview>,
    pub stashes: Option<StashView>,
    pub worktrees: Option<super::git_worktrees::WorktreeView>,
    pub blame: Option<super::git_blame::BlameView>,
    pub actions: Option<super::git_actions::ActionView>,
    pub sync: Option<super::git_sync::View>,
}

pub(super) enum StashRequest {
    List,
    Diff(String),
    Apply(String),
    Create(bool),
}

pub(super) enum StashResult {
    List(Vec<GitStash>),
    Diff(String),
    Changed(&'static str),
}

#[derive(Default)]
pub(super) struct StashView {
    pub entries: Vec<GitStash>,
    pub selection: usize,
    pub diff: Option<String>,
    pub scroll: u16,
    pub pending: Option<Receiver<Result<StashResult, String>>>,
    pub confirmation: Option<(StashRequest, String)>,
    pub notice: Option<String>,
}

impl StashView {
    pub fn replace_entries(&mut self, entries: Vec<GitStash>) {
        self.selection = self
            .entries
            .get(self.selection)
            .and_then(|selected| entries.iter().position(|entry| entry.id == selected.id))
            .unwrap_or_else(|| self.selection.min(entries.len().saturating_sub(1)));
        self.entries = entries;
    }
}

#[derive(Clone, Copy, Default, PartialEq, Eq)]
pub(super) enum ComparisonPane {
    #[default]
    Files,
    Target,
    Base,
}

pub(super) struct BranchReview {
    pub base_label: String,
    pub target_label: String,
    pub target: String,
    pub pane: ComparisonPane,
    pub selection: usize,
    pub pending: Option<Receiver<Result<GitBranchComparison, String>>>,
    pub result: Option<Result<GitBranchComparison, String>>,
    pub source: Option<CommittedSource>,
    pub open_checkout: Option<String>,
}

pub(super) struct CommittedSource {
    pub path: String,
    pub commit: String,
    pub scroll: u16,
    pub pending: Option<Receiver<Result<String, String>>>,
    pub result: Option<Result<String, String>>,
}

impl BranchReview {
    pub fn next_pane(&mut self) {
        self.open_checkout = None;
        self.pane = match self.pane {
            ComparisonPane::Files => ComparisonPane::Target,
            ComparisonPane::Target => ComparisonPane::Base,
            ComparisonPane::Base => ComparisonPane::Files,
        };
        self.selection = 0;
    }

    pub fn move_selection(&mut self, delta: isize) {
        self.open_checkout = None;
        if let Some(Ok(result)) = &self.result {
            let rows = match self.pane {
                ComparisonPane::Files => result.files.len() + 1,
                ComparisonPane::Target => result.target_commits.len(),
                ComparisonPane::Base => result.base_commits.len(),
            };
            self.selection = self
                .selection
                .saturating_add_signed(delta)
                .min(rows.saturating_sub(1));
        }
    }
}

impl HistoryBrowser {
    pub fn selected_branch(&self) -> Option<&crate::git::GitBranch> {
        self.branch
            .checked_sub(1)
            .and_then(|index| self.data.as_ref()?.branches.get(index))
    }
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
