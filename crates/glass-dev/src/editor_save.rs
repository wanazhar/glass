//! Opt-in single-buffer save pipeline: organize imports, format, then atomic save.
use crate::{
    DevelopmentWorkspace,
    development::{Actor, EditorBuffer, editor::apply_lsp_text_edits, project::EditorConfig},
};
use serde_json::{Value, json};
use std::time::Duration;
#[derive(Clone, Debug)]
pub(crate) struct Settings {
    pub format: bool,
    pub imports: bool,
    pub server: Option<String>,
    tab_size: u8,
    insert_spaces: bool,
}
impl Settings {
    pub fn enabled(&self) -> bool {
        self.format || self.imports
    }
}
pub(crate) fn settings(config: &EditorConfig, path: &str) -> Settings {
    let extension = std::path::Path::new(path)
        .extension()
        .and_then(|s| s.to_str())
        .unwrap_or("");
    let language = match extension {
        "rs" => "rust",
        "py" => "python",
        "js" | "jsx" | "mjs" | "cjs" => "javascript",
        "ts" | "tsx" => "typescript",
        "rb" => "ruby",
        other => other,
    };
    let local = config
        .languages
        .get(language)
        .or_else(|| config.languages.get(extension));
    let base = &config.save_actions;
    Settings {
        format: local
            .and_then(|c| c.format)
            .or(base.format)
            .unwrap_or(false),
        imports: local
            .and_then(|c| c.organize_imports)
            .or(base.organize_imports)
            .unwrap_or(false),
        server: local
            .and_then(|c| c.server.clone())
            .or_else(|| base.server.clone()),
        tab_size: local
            .and_then(|c| c.tab_size)
            .or(base.tab_size)
            .unwrap_or(4),
        insert_spaces: local
            .and_then(|c| c.insert_spaces)
            .or(base.insert_spaces)
            .unwrap_or(true),
    }
}
fn import_edits(edit: &Value, uri: &str, version: i64) -> Result<Vec<Value>, String> {
    let mut edits = Vec::new();
    if let Some(changes) = edit["changes"].as_object() {
        for (target, rows) in changes {
            if target != uri {
                return Err("Save actions cannot edit other files; use Refactor selected code for a multi-file preview".into());
            }
            edits.extend(
                rows.as_array()
                    .ok_or("Invalid import edits")?
                    .iter()
                    .cloned(),
            );
        }
    }
    if let Some(changes) = edit["documentChanges"].as_array() {
        for change in changes {
            if !change["kind"].is_null()
                || change["textDocument"]["uri"] != uri
                || change["textDocument"]["version"]
                    .as_i64()
                    .is_some_and(|v| v != version)
            {
                return Err("Import action contains a resource operation, another file, or stale document version".into());
            }
            edits.extend(
                change["edits"]
                    .as_array()
                    .ok_or("Invalid import text edits")?
                    .iter()
                    .cloned(),
            );
        }
    }
    Ok(edits)
}
pub(crate) fn save(
    workspace: &mut DevelopmentWorkspace,
    requested: &EditorBuffer,
) -> Result<EditorBuffer, String> {
    let current = workspace
        .project()
        .buffer(&requested.path)
        .ok_or("Save buffer was closed")?;
    if current.content != requested.content
        || current.original_hash != requested.original_hash
        || current.original_exists != requested.original_exists
    {
        return Err("Buffer changed before save actions started; save again".into());
    }
    let options = settings(&workspace.project().config().editor, &requested.path);
    if !options.enabled() {
        return workspace
            .project_mut()
            .save_buffer(&requested.path)
            .map_err(|e| e.to_string());
    }
    if !(1..=16).contains(&options.tab_size) {
        return Err("Save action tab_size must be 1..16".into());
    }
    let name = if let Some(name) = options.server.clone() {
        name
    } else {
        let names: Vec<_> = workspace.language().names().map(str::to_owned).collect();
        if names.len() != 1 {
            return Err(
                "Configure editor.save_actions.server or start exactly one language server".into(),
            );
        }
        names[0].clone()
    };
    let mut text = requested.content.clone();
    {
        let client = workspace
            .language()
            .client_mut(&name)
            .map_err(|e| e.to_string())?;
        let result = (|| -> Result<(), String> {
            if options.imports {
                let document = client
                    .sync_document_with_content(&requested.path, &text)
                    .map_err(|e| e.to_string())?;
                let last = text.split('\n').next_back().unwrap_or_default();
                let result=client.raw_request("textDocument/codeAction",json!({"textDocument":{"uri":document.uri},"range":{"start":{"line":0,"character":0},"end":{"line":text.split('\n').count()-1,"character":last.encode_utf16().count()}},"context":{"diagnostics":[],"only":["source.organizeImports"],"triggerKind":1}}),Duration::from_secs(15)).map_err(|e|e.to_string())?.result;
                if let Some(action) = result.as_array().into_iter().flatten().take(32).find(|a| {
                    a["kind"].as_str().is_some_and(|k| {
                        k == "source.organizeImports" || k.starts_with("source.organizeImports.")
                    }) && a["disabled"].is_null()
                }) {
                    let action = if action["edit"].is_null() {
                        client
                            .raw_request(
                                "codeAction/resolve",
                                action.clone(),
                                Duration::from_secs(15),
                            )
                            .map_err(|e| e.to_string())?
                            .result
                    } else {
                        action.clone()
                    };
                    if !action["command"].is_null() {
                        return Err("Organize imports requires a command-backed action; use the refactor preview".into());
                    }
                    if action["edit"].is_null() {
                        return Err("Organize imports did not return text edits".into());
                    }
                    let edits = import_edits(&action["edit"], &document.uri, document.version)?;
                    text = apply_lsp_text_edits(&text, &edits)?;
                }
            }
            if options.format {
                let document = client
                    .sync_document_with_content(&requested.path, &text)
                    .map_err(|e| e.to_string())?;
                let edits=client.raw_request("textDocument/formatting",json!({"textDocument":{"uri":document.uri},"options":{"tabSize":options.tab_size,"insertSpaces":options.insert_spaces}}),Duration::from_secs(15)).map_err(|e|e.to_string())?.result;
                if !edits.is_null() {
                    text = apply_lsp_text_edits(
                        &text,
                        edits.as_array().ok_or("Formatter must return text edits")?,
                    )?;
                }
            }
            if text.len() > crate::development::MAX_BUFFER_BYTES || text.contains('\0') {
                return Err("Save action produced unsupported or oversized text".into());
            }
            Ok(())
        })();
        if let Err(error) = result {
            let _ = client.sync_document_with_content(&requested.path, &requested.content);
            return Err(format!(
                "Save actions failed: {error}. Buffer and disk were retained."
            ));
        }
    }
    let project = workspace.project_mut();
    if project.buffer(&requested.path).is_none_or(|b| {
        b.content != requested.content || b.original_hash != requested.original_hash
    }) {
        return Err("Source changed while formatting; save again".into());
    }
    if text != requested.content {
        project
            .edit_buffer(&requested.path, text, Actor::local())
            .map_err(|e| e.to_string())?;
        let content = &project.buffer(&requested.path).unwrap().content;
        let line = requested
            .cursor_line
            .min(content.split('\n').count() as u32)
            .max(1);
        let column = requested
            .cursor_column
            .min(
                content
                    .split('\n')
                    .nth(line as usize - 1)
                    .unwrap_or_default()
                    .chars()
                    .count() as u32
                    + 1,
            )
            .max(1);
        project
            .set_buffer_cursor(&requested.path, line, column)
            .map_err(|e| e.to_string())?;
        project
            .set_buffer_selection(&requested.path, None, Actor::local())
            .map_err(|e| e.to_string())?;
    }
    project
        .save_buffer(&requested.path)
        .map_err(|e| e.to_string())
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn language_overrides_inherit_defaults_and_imports_reject_cross_file_or_stale_edits() {
        let c:EditorConfig=serde_json::from_value(json!({"save_actions":{"format":true,"server":"main"},"languages":{"rust":{"organize_imports":true}}})).unwrap();
        let rust = settings(&c, "a.rs");
        assert!(rust.format && rust.imports);
        assert_eq!(rust.server.as_deref(), Some("main"));
        assert!(!settings(&c, "a.py").imports);
        assert!(import_edits(&json!({"changes":{"file:///other":[]}}), "file:///a", 1).is_err());
        assert!(import_edits(&json!({"documentChanges":[{"textDocument":{"uri":"file:///a","version":2},"edits":[]}]}),"file:///a",1).is_err());
    }
}
