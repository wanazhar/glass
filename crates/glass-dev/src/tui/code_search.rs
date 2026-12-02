use std::sync::{Arc, mpsc::Receiver};

use sha2::{Digest, Sha256};

use crate::development::{Actor, MAX_BUFFER_BYTES, ProjectWorkspace};

const MAX_REPLACEMENT_FILES: usize = 16;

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
    pub replacement: String,
    pub editing_replacement: bool,
    pub preview: Option<Arc<ReplacementPreview>>,
    pub preview_pending: Option<Receiver<Result<ReplacementPreview, String>>>,
    pub apply_pending: Option<Receiver<Result<usize, String>>>,
    pub replacement_file: usize,
    pub replacement_scroll: usize,
    pub replacement_column: usize,
}

pub(super) struct ReplacementPreview {
    pub files: Vec<ReplacementFile>,
    pub files_skipped: usize,
}

pub(super) struct ReplacementFile {
    pub path: String,
    pub diff: String,
    disk_stamp: [u8; 32],
    original: String,
    proposed: String,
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
        if self.editing_replacement {
            edit(&mut self.replacement);
            self.error = None;
            return;
        }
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

pub(super) fn preview_replacement(
    project: &mut ProjectWorkspace,
    pattern: &str,
    scope: &str,
    regex: bool,
    replacement: &str,
) -> Result<ReplacementPreview, String> {
    let expression = crate::development::agent::editor_search_expression(pattern, regex, true)
        .map_err(|error| error.to_string())?;
    let call = crate::development::ToolCall {
        id: "code-replace-preview".into(),
        name: "glass.file.grep".into(),
        arguments: serde_json::json!({"path": scope, "regex": regex, "ignoreCase": true, "limit": 500}),
    };
    let results = crate::development::agent::grep_tool_files(project, &call, pattern, true)
        .map_err(|error| error.to_string())?;
    let results: SearchResults =
        serde_json::from_value(results).map_err(|error| error.to_string())?;
    if results.truncated {
        return Err("Preview exceeds the search limit. Narrow the query or scope.".into());
    }
    let paths: std::collections::BTreeSet<_> =
        results.matches.into_iter().map(|hit| hit.path).collect();
    if paths.len() > MAX_REPLACEMENT_FILES {
        return Err(format!(
            "Preview supports up to {MAX_REPLACEMENT_FILES} files. Narrow the scope."
        ));
    }
    let mut files = Vec::new();
    for path in paths {
        let disk = project
            .read_file_snapshot(&path)
            .map_err(|error| error.to_string())?;
        let disk_stamp = Sha256::digest(disk.as_bytes());
        if project.buffer(&path).is_some_and(|buffer| {
            !buffer.original_exists || buffer.original_hash != format!("{disk_stamp:x}")
        }) {
            return Err(format!(
                "{path} changed on disk. Reconcile its open buffer before replacing."
            ));
        }
        let original = project
            .buffer(&path)
            .map_or_else(|| disk.clone(), |buffer| buffer.content.clone());
        let (proposed, diff) = replace_lines(&expression, &original, replacement)?;
        if proposed != original {
            files.push(ReplacementFile {
                path,
                diff,
                disk_stamp: disk_stamp.into(),
                original,
                proposed,
            });
        }
    }
    Ok(ReplacementPreview {
        files,
        files_skipped: results.files_skipped,
    })
}

fn replace_lines(
    expression: &regex::Regex,
    source: &str,
    replacement: &str,
) -> Result<(String, String), String> {
    let mut proposed = String::with_capacity(source.len());
    let mut diff = String::new();
    for (index, raw) in source.split_inclusive('\n').enumerate() {
        let (line, ending) = if let Some(line) = raw.strip_suffix("\r\n") {
            (line, "\r\n")
        } else if let Some(line) = raw.strip_suffix('\n') {
            (line, "\n")
        } else {
            (raw, "")
        };
        let before = proposed.len();
        let mut tail = 0;
        for hit in expression.find_iter(line) {
            let prefix = &line[tail..hit.start()];
            if proposed.len() + prefix.len() + replacement.len() > MAX_BUFFER_BYTES {
                return Err("Replacement would exceed the editor buffer limit".into());
            }
            proposed.push_str(prefix);
            proposed.push_str(replacement);
            tail = hit.end();
        }
        proposed.push_str(&line[tail..]);
        let updated = &proposed[before..];
        if updated != line {
            use std::fmt::Write;
            let number = index + 1;
            let _ = writeln!(diff, "@@ -{number},1 +{number},1 @@\n-{line}\n+{updated}");
        }
        proposed.push_str(ending);
        if proposed.len() > MAX_BUFFER_BYTES {
            return Err("Replacement would exceed the editor buffer limit".into());
        }
    }
    Ok((proposed, diff))
}

pub(super) fn apply_replacement(
    project: &mut ProjectWorkspace,
    preview: &ReplacementPreview,
) -> Result<usize, String> {
    let actor = Actor::local();
    for file in &preview.files {
        let disk = project
            .read_file_snapshot(&file.path)
            .map_err(|error| error.to_string())?;
        let stamp: [u8; 32] = Sha256::digest(disk.as_bytes()).into();
        let current = project
            .buffer(&file.path)
            .map_or(disk.as_str(), |buffer| buffer.content.as_str());
        if stamp != file.disk_stamp || current != file.original {
            return Err(format!(
                "{} changed. Build a new replacement preview.",
                file.path
            ));
        }
    }
    for file in &preview.files {
        let buffer = project
            .open_buffer(&file.path, actor.clone())
            .map_err(|error| error.to_string())?;
        if buffer.content != file.original {
            return Err(format!(
                "{} changed. Build a new replacement preview.",
                file.path
            ));
        }
    }
    for file in &preview.files {
        project
            .edit_buffer(&file.path, file.proposed.clone(), actor.clone())
            .map_err(|error| error.to_string())?;
    }
    Ok(preview.files.len())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn replacement_refuses_a_stale_file_before_editing_other_buffers() {
        let root = std::env::temp_dir().join(crate::thread_store::random_id("replace").unwrap());
        std::fs::create_dir(&root).unwrap();
        std::fs::write(root.join("a.txt"), "old old\r\n").unwrap();
        std::fs::write(root.join("b.txt"), "old\n").unwrap();
        let mut project = ProjectWorkspace::open(&root).unwrap();
        project.open_buffer("a.txt", Actor::local()).unwrap();
        project
            .edit_buffer("a.txt", "old old unsaved\r\n".into(), Actor::local())
            .unwrap();
        let preview = preview_replacement(&mut project, "old", "", false, "new").unwrap();
        assert_eq!(preview.files.len(), 2);
        std::fs::write(root.join("b.txt"), "old external\n").unwrap();
        assert!(
            apply_replacement(&mut project, &preview)
                .unwrap_err()
                .contains("b.txt changed")
        );
        assert_eq!(
            project.buffer("a.txt").unwrap().content,
            "old old unsaved\r\n"
        );

        let preview = preview_replacement(&mut project, "old", "", false, "new").unwrap();
        assert_eq!(apply_replacement(&mut project, &preview).unwrap(), 2);
        assert_eq!(
            project.buffer("a.txt").unwrap().content,
            "new new unsaved\r\n"
        );
        assert_eq!(project.buffer("b.txt").unwrap().content, "new external\n");
        assert_eq!(
            std::fs::read_to_string(root.join("a.txt")).unwrap(),
            "old old\r\n"
        );
        std::fs::remove_dir_all(root).unwrap();
    }
}
