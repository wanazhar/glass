//! Project snippets use a bounded VS Code-style JSON catalog.
use super::code_assist::{Candidate, Capture};
use serde_json::{Value, json};
use std::{fs::OpenOptions, io::Read, path::Path};
pub(super) fn read(root: &Path, capture: &Capture, all: bool) -> Result<Vec<Candidate>, String> {
    let path = root.join(".glass/snippets.json");
    if let Ok(metadata) = std::fs::symlink_metadata(root.join(".glass"))
        && metadata.file_type().is_symlink()
    {
        return Err("Project snippet directory must not be a symlink".into());
    }
    let mut options = OpenOptions::new();
    options.read(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK);
    }
    let file = match options.open(&path) {
        Ok(f) => f,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(e) => return Err(format!("Cannot read project snippets: {e}")),
    };
    if !file.metadata().map_err(|e| e.to_string())?.is_file() {
        return Err("Project snippets must be a regular JSON file".into());
    }
    let mut bytes = Vec::new();
    file.take(256 * 1024 + 1)
        .read_to_end(&mut bytes)
        .map_err(|e| e.to_string())?;
    if bytes.len() > 256 * 1024 {
        return Err("Project snippet catalog exceeds 256 KiB".into());
    }
    let value: Value =
        serde_json::from_slice(&bytes).map_err(|e| format!("Invalid .glass/snippets.json: {e}"))?;
    let object = value
        .as_object()
        .ok_or("Project snippets must be a JSON object keyed by snippet name")?;
    if object.len() > 256 {
        return Err("Project snippet catalog exceeds 256 entries".into());
    }
    let extension = Path::new(&capture.path)
        .extension()
        .and_then(|s| s.to_str())
        .unwrap_or_default();
    let language = super::file_view::classify(&capture.path)
        .label()
        .to_lowercase();
    let offset =
        crate::development::editor::text_position_offset(&capture.content, capture.position)
            .ok_or("Invalid snippet cursor")?;
    let prefix = capture.content[..offset]
        .rsplit(|c: char| !c.is_alphanumeric() && c != '_')
        .next()
        .unwrap_or_default();
    let mut rows = Vec::new();
    for (name, item) in object {
        if let Some(scope) = item["scope"].as_str()
            && !scope
                .split(',')
                .any(|s| s.trim() == extension || s.trim() == language)
        {
            continue;
        }
        let prefixes: Vec<_> = item["prefix"]
            .as_str()
            .into_iter()
            .chain(
                item["prefix"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .filter_map(Value::as_str),
            )
            .collect();
        if prefixes.is_empty()
            || prefixes
                .iter()
                .any(|p| p.len() > 240 || p.chars().any(char::is_control))
        {
            return Err(format!(
                "Snippet {name} needs a bounded prefix string or array"
            ));
        }
        if !all && !prefixes.iter().any(|p| p.starts_with(prefix)) {
            continue;
        }
        let body = if let Some(body) = item["body"].as_str() {
            body.into()
        } else if let Some(lines) = item["body"].as_array() {
            if lines.iter().any(|line| !line.is_string()) {
                return Err(format!("Snippet {name} body lines must be strings"));
            }
            lines
                .iter()
                .filter_map(Value::as_str)
                .collect::<Vec<_>>()
                .join("\n")
        } else {
            return Err(format!("Snippet {name} needs a body"));
        };
        if name.len() > 240 || name.chars().any(char::is_control) || body.len() > 64 * 1024 {
            return Err(format!("Snippet {name} exceeds name/body limits"));
        }
        let description = item["description"].as_str().unwrap_or("Project snippet");
        rows.push(Candidate{label:format!("{} · {name}",prefixes[0]),detail:super::code_assist::documentation(&json!(format!("{description}\n\n{body}"))),item:json!({"label":prefixes[0],"insertText":body,"insertTextFormat":2,"documentation":description,"__glassProjectSnippet":true}),group:None});
    }
    Ok(rows)
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn project_catalog_filters_scope_and_prefix_without_a_language_server() {
        let root =
            std::env::temp_dir().join(crate::thread_store::random_id("project-snippets").unwrap());
        std::fs::create_dir_all(root.join(".glass")).unwrap();
        std::fs::write(root.join(".glass/snippets.json"),r#"{"Function":{"prefix":"fun","scope":"rust","body":["fn ${1:name}() {","  $0","}"]},"Other":{"prefix":"py","scope":"python","body":"pass"}}"#).unwrap();
        let c = Capture {
            path: "a.rs".into(),
            server: String::new(),
            content: "fu".into(),
            disk: "fu".into(),
            position: crate::development::TextPosition { line: 1, column: 3 },
        };
        assert_eq!(read(&root, &c, false).unwrap().len(), 1);
        std::fs::remove_dir_all(root).unwrap();
    }
}
