//! Selection-aware LSP actions reviewed through the shared workspace-edit UI.
use super::problems::{QuickFix, QuickFixEdit, QuickFixes};
use crate::development::{DiagnosticPosition, TextPosition};

pub(super) struct Request {
    pub server: String,
    pub path: String,
    pub start: TextPosition,
    pub end: TextPosition,
    pub content: String,
}
fn protocol_position(content: &str, position: TextPosition) -> Result<DiagnosticPosition, String> {
    let line = content
        .split('\n')
        .nth(position.line.saturating_sub(1) as usize)
        .ok_or("Selection is outside the source buffer")?;
    let offset = position.column.saturating_sub(1) as usize;
    if offset > line.chars().count() {
        return Err("Selection column is outside the source line".into());
    }
    let units: usize = line.chars().take(offset).map(char::len_utf16).sum();
    Ok(DiagnosticPosition {
        line: position.line,
        character: units as u32 + 1,
    })
}
pub(super) fn execute(
    workspace: &mut crate::workspace::DevelopmentWorkspace,
    request: Request,
) -> Result<QuickFixes, String> {
    let project = workspace.project();
    let path = project
        .normalize_existing_file_path(&request.path)
        .map_err(|e| e.to_string())?;
    let original = project
        .buffer_or_file_content(&path)
        .map_err(|e| e.to_string())?;
    if original != request.content {
        return Err("Source changed before requesting refactors. Choose the range again.".into());
    }
    let disk = project
        .read_file_snapshot(&path)
        .map_err(|e| e.to_string())?;
    let start = protocol_position(&original, request.start)?;
    let end = protocol_position(&original, request.end)?;
    let mut documents: Vec<_> = project
        .buffers()
        .map(|b| (b.path.clone(), b.content.clone()))
        .collect();
    if !documents.iter().any(|(p, _)| p == &path) {
        documents.push((path.clone(), original.clone()));
    }
    let server = if request.server.is_empty() {
        let names: Vec<_> = workspace.language().names().map(str::to_owned).collect();
        if names.len() != 1 {
            return Err("Choose a running language server with lsp actions SERVER".into());
        }
        names[0].clone()
    } else {
        request.server
    };
    let response = workspace
        .language()
        .refactor_actions(&server, &path, start, end, &documents)
        .map_err(|e| e.to_string())?;
    let mut rows = Vec::new();
    for action in response.result.as_array().into_iter().flatten().take(32) {
        let Some(kind) = action["kind"].as_str() else {
            continue;
        };
        if !(kind == "refactor"
            || kind.starts_with("refactor.")
            || kind == "source.organizeImports"
            || kind == "source.fixAll"
            || kind.starts_with("source.fixAll."))
            || !action["disabled"].is_null()
            || !action["command"].is_null()
        {
            continue;
        }
        let Some(title) = action["title"].as_str() else {
            continue;
        };
        let title: String = title
            .lines()
            .next()
            .unwrap_or_default()
            .chars()
            .filter(|c| !c.is_control())
            .take(240)
            .collect();
        if title.is_empty() {
            continue;
        }
        let Ok(preview) =
            super::code_search::preview_workspace_edit(workspace.project(), &action["edit"])
        else {
            continue;
        };
        if preview.files.is_empty() {
            continue;
        }
        rows.push(QuickFix {
            title,
            edit: QuickFixEdit::Workspace(std::sync::Arc::new(preview)),
        });
        if rows.len() == 16 {
            break;
        }
    }
    Ok(QuickFixes {
        path,
        diagnostic: None,
        original,
        disk,
        rows,
    })
}
impl super::state::DevTuiState {
    pub(super) fn poll_refactor_request(
        &mut self,
        worker: &super::snapshot::SnapshotWorker,
    ) -> bool {
        let Some(server) = self.problems.refactor_request.take() else {
            return false;
        };
        if self.editor_input_pending() {
            self.problems.refactor_request = Some(server);
            return false;
        }
        let (start, end) = self
            .focused_editor_selection
            .as_ref()
            .filter(|s| !s.is_empty())
            .map_or_else(
                || {
                    let cursor = TextPosition {
                        line: self.focused_editor_line,
                        column: self.focused_editor_column,
                    };
                    (cursor, cursor)
                },
                |selection| selection.ordered(),
            );
        self.problems.clear_fixes();
        self.problems.refactors = true;
        self.problems.open = true;
        let request = Request {
            server,
            path: self.focused_editor_path.clone(),
            start,
            end,
            content: self.focused_editor_content.clone(),
        };
        match worker.refactor_actions(request) {
            Ok(pending) => self.problems.fix_pending = Some(pending),
            Err(error) => self.problems.fix_notice = Some(error),
        }
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn refactor_selection_uses_utf16_coordinates() {
        let position = protocol_position("x😀name\n", TextPosition { line: 1, column: 3 }).unwrap();
        assert_eq!(position.character, 4);
        assert!(protocol_position("x", TextPosition { line: 1, column: 9 }).is_err());
    }
    #[test]
    fn refactors_sync_unsaved_documents_resolve_actions_and_reject_stale_preview() {
        if std::process::Command::new("python3")
            .arg("--version")
            .output()
            .is_err()
        {
            return;
        }
        let root =
            std::env::temp_dir().join(crate::thread_store::random_id("refactor-actions").unwrap());
        std::fs::create_dir(&root).unwrap();
        for path in ["main.rs", "helper.rs"] {
            std::fs::write(root.join(path), "fn old() {}\n").unwrap();
        }
        let mut workspace = crate::workspace::DevelopmentWorkspace::open(&root).unwrap();
        for path in ["main.rs", "helper.rs"] {
            workspace
                .project_mut()
                .open_buffer(path, crate::development::Actor::local())
                .unwrap();
            workspace
                .project_mut()
                .edit_buffer(
                    path,
                    "// unsaved\nfn old() {}\n".into(),
                    crate::development::Actor::local(),
                )
                .unwrap();
        }
        workspace
            .language()
            .start(
                "fixture",
                &crate::lsp::LanguageServerConfig {
                    command: "python3".into(),
                    arguments: vec![format!(
                        "{}/tests/fixtures/fake_lsp_refactors.py",
                        env!("CARGO_MANIFEST_DIR")
                    )],
                },
            )
            .unwrap();
        let fixes = execute(
            &mut workspace,
            Request {
                server: "fixture".into(),
                path: "main.rs".into(),
                start: TextPosition { line: 2, column: 4 },
                end: TextPosition { line: 2, column: 7 },
                content: "// unsaved\nfn old() {}\n".into(),
            },
        )
        .unwrap();
        assert_eq!(fixes.rows.len(), 2);
        assert_eq!(fixes.rows[1].title, "Organize imports");
        let QuickFixEdit::Workspace(preview) = &fixes.rows[0].edit else {
            panic!("workspace edit")
        };
        assert_eq!(preview.files.len(), 2);
        super::super::code_search::validate_preview(workspace.project(), preview).unwrap();
        std::fs::write(root.join("helper.rs"), "external change\n").unwrap();
        assert!(super::super::code_search::validate_preview(workspace.project(), preview).is_err());
        std::fs::write(root.join("helper.rs"), "fn old() {}\n").unwrap();
        assert_eq!(
            super::super::code_search::apply_replacement(workspace.project_mut(), preview).unwrap(),
            2
        );
        for path in ["main.rs", "helper.rs"] {
            assert!(
                workspace
                    .project()
                    .buffer_or_file_content(path)
                    .unwrap()
                    .contains("fn extracted()")
            );
            assert_eq!(
                std::fs::read_to_string(root.join(path)).unwrap(),
                "fn old() {}\n"
            );
        }
        std::fs::remove_dir_all(root).unwrap();
    }
}
