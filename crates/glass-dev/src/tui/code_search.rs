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
    pub quick_fix_title: Option<String>,
    pub rename_preview: bool,
}

pub(super) struct ReplacementPreview {
    pub resource: Option<Arc<crate::development::project::resource_edits::Plan>>,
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
    #[serde(default)]
    pub context_before: Vec<String>,
    #[serde(default)]
    pub context_after: Vec<String>,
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
        resource: None,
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
    if let Some(plan) = &preview.resource {
        return project.apply_resource_plan(plan);
    }
    let actor = Actor::local();
    validate_preview(project, preview)?;
    for file in &preview.files {
        let buffer = project
            .open_buffer(&file.path, actor.clone())
            .map_err(|error| error.to_string())?;
        if buffer.content != file.original {
            return Err(format!("{} changed. Request a new preview.", file.path));
        }
    }
    for file in &preview.files {
        project
            .edit_buffer(&file.path, file.proposed.clone(), actor.clone())
            .map_err(|error| error.to_string())?;
    }
    Ok(preview.files.len())
}

pub(super) fn validate_preview(
    project: &ProjectWorkspace,
    preview: &ReplacementPreview,
) -> Result<(), String> {
    if let Some(plan) = &preview.resource {
        return plan.validate(project);
    }
    for file in &preview.files {
        let disk = project
            .read_file_snapshot(&file.path)
            .map_err(|error| error.to_string())?;
        let stamp: [u8; 32] = Sha256::digest(disk.as_bytes()).into();
        let current = project
            .buffer(&file.path)
            .map_or(disk.as_str(), |buffer| buffer.content.as_str());
        if stamp != file.disk_stamp || current != file.original {
            return Err(format!("{} changed. Request a new preview.", file.path));
        }
    }
    Ok(())
}

pub(super) fn preview_workspace_edit(
    project: &ProjectWorkspace,
    edit: &serde_json::Value,
) -> Result<ReplacementPreview, String> {
    let edit_value = edit.get("result").unwrap_or(edit);
    if edit_value["documentChanges"]
        .as_array()
        .is_some_and(|changes| changes.iter().any(|change| change.get("kind").is_some()))
    {
        let plan = crate::development::project::resource_edits::Plan::prepare(project, edit)?;
        let files = plan
            .nodes
            .iter()
            .filter_map(|node| {
                let original = plan.original_text(&node.path).unwrap_or_default();
                let proposed = node.content.as_deref().unwrap_or_default();
                let operation = match (&node.content, &node.origin) {
                    (None, _) => "DELETE",
                    (Some(_), Some(origin)) if origin != &node.path => "RENAME",
                    (Some(_), None) => "CREATE",
                    _ => "EDIT",
                };
                if original == proposed && operation == "EDIT" {
                    return None;
                }
                Some(ReplacementFile {
                    path: node.path.clone(),
                    diff: format!(
                        "{operation} {}{}\n{}",
                        node.path,
                        node.origin
                            .as_ref()
                            .filter(|origin| *origin != &node.path)
                            .map(|origin| format!(" from {origin}"))
                            .unwrap_or_default(),
                        workspace_diff(&node.path, original, proposed)
                    ),
                    disk_stamp: [0; 32],
                    original: original.into(),
                    proposed: proposed.into(),
                })
            })
            .collect();
        return Ok(ReplacementPreview {
            files,
            files_skipped: 0,
            resource: Some(Arc::new(plan)),
        });
    }
    let mut files = Vec::new();
    let mut seen = std::collections::BTreeSet::new();
    let mut bytes = 0usize;
    for (uri, edits) in super::state::lsp_workspace_edit_entries(edit)? {
        let uri = url::Url::parse(&uri).map_err(|error| error.to_string())?;
        if uri.scheme() != "file"
            || uri
                .host_str()
                .is_some_and(|host| host != "localhost" && !host.is_empty())
        {
            return Err("Quick fixes require local project files".into());
        }
        let absolute = uri
            .to_file_path()
            .map_err(|()| "Invalid quick-fix file URI")?
            .canonicalize()
            .map_err(|error| error.to_string())?;
        let relative = super::state::relative_workspace_path(project.root(), &absolute)
            .ok_or("Quick fix targets a file outside this project")?;
        let relative = relative
            .to_str()
            .ok_or("Quick-fix path is not UTF-8")?
            .replace(std::path::MAIN_SEPARATOR, "/");
        let path = project
            .normalize_existing_file_path(&relative)
            .map_err(|error| error.to_string())?;
        if !seen.insert(path.clone()) {
            return Err("Quick fix addresses the same file more than once".into());
        }
        let disk = project
            .read_file_snapshot(&path)
            .map_err(|error| error.to_string())?;
        let disk_stamp = Sha256::digest(disk.as_bytes());
        if project.buffer(&path).is_some_and(|buffer| {
            !buffer.original_exists || buffer.original_hash != format!("{disk_stamp:x}")
        }) {
            return Err(format!(
                "{path} changed on disk. Reconcile its buffer before requesting fixes."
            ));
        }
        let original = project
            .buffer(&path)
            .map_or(disk, |buffer| buffer.content.clone());
        let proposed = super::state::apply_lsp_text_edits(&original, &edits)?;
        if original == proposed {
            continue;
        }
        if proposed.len() > MAX_BUFFER_BYTES || original.contains('\0') || proposed.contains('\0') {
            return Err("Quick fix exceeds the text buffer limit".into());
        }
        let diff = workspace_diff(&path, &original, &proposed);
        bytes = bytes
            .saturating_add(original.len())
            .saturating_add(proposed.len())
            .saturating_add(diff.len());
        if bytes > 16 * 1024 * 1024 {
            return Err("Quick-fix preview exceeds 16 MiB".into());
        }
        files.push(ReplacementFile {
            path,
            disk_stamp: disk_stamp.into(),
            original,
            proposed,
            diff,
        });
    }
    Ok(ReplacementPreview {
        resource: None,
        files,
        files_skipped: 0,
    })
}

fn workspace_diff(path: &str, original: &str, proposed: &str) -> String {
    use std::fmt::Write;
    let old: Vec<_> = original.split_inclusive('\n').collect();
    let new: Vec<_> = proposed.split_inclusive('\n').collect();
    let prefix = old
        .iter()
        .zip(&new)
        .take_while(|(old, new)| old == new)
        .count();
    let suffix = old[prefix..]
        .iter()
        .rev()
        .zip(new[prefix..].iter().rev())
        .take_while(|(old, new)| old == new)
        .count();
    let old = &old[prefix..old.len() - suffix];
    let new = &new[prefix..new.len() - suffix];
    let mut diff = format!(
        "--- a/{path}\n+++ b/{path}\n@@ -{},{} +{},{} @@\n",
        prefix + usize::from(!old.is_empty()),
        old.len(),
        prefix + usize::from(!new.is_empty()),
        new.len()
    );
    for (marker, lines) in [('-', old), ('+', new)] {
        for line in lines {
            let _ = write!(diff, "{marker}{line}");
            if !line.ends_with('\n') {
                diff.push_str("\n\\ No newline at end of file\n");
            }
        }
    }
    diff
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn workspace_fix_preflights_all_files_and_preserves_unsaved_unicode_text() {
        let root =
            std::env::temp_dir().join(crate::thread_store::random_id("workspace-fix").unwrap());
        std::fs::create_dir(&root).unwrap();
        std::fs::write(root.join("a.rs"), "let wrong = 1;\n").unwrap();
        std::fs::write(root.join("b.rs"), "// base\n").unwrap();
        let outside = root.with_extension("rs");
        std::fs::write(&outside, "outside\n").unwrap();
        let mut project = ProjectWorkspace::open(&root).unwrap();
        project.open_buffer("b.rs", Actor::local()).unwrap();
        project
            .edit_buffer("b.rs", "// 😀 wrong\n".into(), Actor::local())
            .unwrap();
        let uri_a = url::Url::from_file_path(root.join("a.rs"))
            .unwrap()
            .to_string();
        let uri_b = url::Url::from_file_path(root.join("b.rs"))
            .unwrap()
            .to_string();
        let edit_a = serde_json::json!({"range":{"start":{"line":0,"character":4},"end":{"line":0,"character":9}},"newText":"right"});
        let edit_b = serde_json::json!({"range":{"start":{"line":0,"character":6},"end":{"line":0,"character":11}},"newText":"right"});
        let edit = serde_json::json!({"documentChanges":[
            {"textDocument":{"uri":uri_a},"edits":[edit_a.clone()]},
            {"textDocument":{"uri":uri_b},"edits":[edit_b]}
        ]});
        let preview = preview_workspace_edit(&project, &edit).unwrap();
        assert_eq!(preview.files.len(), 2);
        assert!(preview.files[1].diff.contains("+// 😀 right"));
        let outside_edit = serde_json::json!({"documentChanges":[
            {"textDocument":{"uri":url::Url::from_file_path(&outside).unwrap().to_string()},"edits":[edit_a]}
        ]});
        assert!(preview_workspace_edit(&project, &outside_edit).is_err());
        assert!(
            preview_workspace_edit(
                &project,
                &serde_json::json!({"documentChanges":[{"kind":"create","uri":uri_a}]})
            )
            .is_err()
        );

        std::fs::write(root.join("b.rs"), "// external\n").unwrap();
        assert!(
            apply_replacement(&mut project, &preview)
                .unwrap_err()
                .contains("b.rs changed")
        );
        assert!(project.buffer("a.rs").is_none());
        assert_eq!(project.buffer("b.rs").unwrap().content, "// 😀 wrong\n");
        std::fs::write(root.join("b.rs"), "// base\n").unwrap();
        project
            .edit_buffer("b.rs", "// changed draft\n".into(), Actor::local())
            .unwrap();
        assert!(apply_replacement(&mut project, &preview).is_err());
        assert!(project.buffer("a.rs").is_none());
        project
            .edit_buffer("b.rs", "// 😀 wrong\n".into(), Actor::local())
            .unwrap();
        assert_eq!(apply_replacement(&mut project, &preview).unwrap(), 2);
        assert_eq!(project.buffer("a.rs").unwrap().content, "let right = 1;\n");
        assert_eq!(project.buffer("b.rs").unwrap().content, "// 😀 right\n");
        assert_eq!(
            std::fs::read_to_string(root.join("a.rs")).unwrap(),
            "let wrong = 1;\n"
        );
        assert_eq!(
            std::fs::read_to_string(root.join("b.rs")).unwrap(),
            "// base\n"
        );
        project.undo_buffer("b.rs").unwrap();
        assert_eq!(project.buffer("b.rs").unwrap().content, "// 😀 wrong\n");
        std::fs::remove_dir_all(root).unwrap();
        std::fs::remove_file(outside).unwrap();
    }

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
