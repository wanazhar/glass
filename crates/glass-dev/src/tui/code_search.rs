use std::sync::mpsc::Receiver;

#[derive(Default)]
pub(super) struct CodeSearch {
    pub open: bool,
    pub query: String,
    pub scope: String,
    pub editing_scope: bool,
    pub regex: bool,
    pub selection: usize,
    pub results: Option<SearchResults>,
    pub pending: Option<Receiver<Result<SearchResults, String>>>,
    pub error: Option<String>,
}

#[derive(serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct SearchResults {
    pub matches: Vec<SourceMatch>,
    pub truncated: bool,
    pub files_skipped: usize,
}

#[derive(Clone, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct SourceMatch {
    pub path: String,
    pub line: u32,
    pub column: u32,
    pub text: String,
    pub line_fingerprint: String,
}

impl CodeSearch {
    pub fn invalidate(&mut self) {
        self.results = None;
        self.error = None;
        self.selection = 0;
    }

    pub fn edit(&mut self, edit: impl FnOnce(&mut String)) {
        edit(if self.editing_scope {
            &mut self.scope
        } else {
            &mut self.query
        });
        self.invalidate();
    }

    pub fn move_selection(&mut self, delta: isize) {
        if let Some(results) = &self.results {
            self.selection = self
                .selection
                .saturating_add_signed(delta)
                .min(results.matches.len().saturating_sub(1));
        }
    }
}
