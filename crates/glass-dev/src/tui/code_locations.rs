//! Navigable, content-pinned source locations from LSP Location and LocationLink.
use super::code_assist::{Candidate, Capture};
use crate::development::{Actor, ProjectWorkspace};
use serde_json::{Value, json};
pub(super) fn rows(project: &ProjectWorkspace, value: &Value) -> Vec<Candidate> {
    let values = value.as_array().cloned().unwrap_or_else(|| {
        if value.is_null() {
            Vec::new()
        } else {
            vec![value.clone()]
        }
    });
    let mut rows = Vec::new();
    let mut seen = std::collections::BTreeSet::new();
    for location in values.iter().take(256) {
        let uri = location["targetUri"]
            .as_str()
            .or_else(|| location["uri"].as_str());
        let Some(uri) = uri else { continue };
        let Ok(uri) = url::Url::parse(uri) else {
            continue;
        };
        if uri.scheme() != "file"
            || uri
                .host_str()
                .is_some_and(|h| h != "localhost" && !h.is_empty())
        {
            continue;
        }
        let Some(absolute) = uri.to_file_path().ok().and_then(|p| p.canonicalize().ok()) else {
            continue;
        };
        let Some(path) = absolute
            .strip_prefix(project.root())
            .ok()
            .and_then(|p| p.to_str())
            .map(|p| p.replace(std::path::MAIN_SEPARATOR, "/"))
        else {
            continue;
        };
        if project.normalize_existing_file_path(&path).is_err() {
            continue;
        }
        let position = location
            .pointer("/targetSelectionRange/start")
            .or_else(|| location.pointer("/targetRange/start"))
            .unwrap_or(&location["range"]["start"]);
        let Ok(content) = project.buffer_or_file_content(&path) else {
            continue;
        };
        let Ok(disk) = project.read_file_snapshot(&path) else {
            continue;
        };
        let Ok(offset) = super::state::lsp_position_byte_offset(&content, position) else {
            continue;
        };
        let Some(position) = crate::development::editor::text_position_at_offset(&content, offset)
        else {
            continue;
        };
        if !seen.insert((path.clone(), position.line, position.column)) {
            continue;
        }
        let line: String = content
            .lines()
            .nth(position.line.saturating_sub(1) as usize)
            .unwrap_or_default()
            .chars()
            .filter(|c| !c.is_control())
            .take(160)
            .collect();
        let detail = content
            .lines()
            .enumerate()
            .skip(position.line.saturating_sub(3) as usize)
            .take(6)
            .map(|(n, s)| {
                if n as u32 + 1 == position.line {
                    format!("›{}:{}{s}", n + 1, position.column)
                } else {
                    format!(" {} ·  {s}", n + 1)
                }
            })
            .collect::<Vec<_>>()
            .join("\n")
            .chars()
            .filter(|c| !c.is_control() || *c == '\n')
            .take(4096)
            .collect::<String>();
        rows.push(Candidate{label:format!("{}:{} · {}",position.line,position.column,line),detail,item:json!({"path":path,"line":position.line,"column":position.column,"contentHash":crate::git::diff_fingerprint(&content),"diskHash":crate::git::diff_fingerprint(&disk)}),group:Some(path.clone())});
    }
    rows.sort_by_key(|row| {
        (
            row.group.clone().unwrap_or_default(),
            row.item["line"].as_u64().unwrap_or(0),
            row.item["column"].as_u64().unwrap_or(0),
        )
    });
    rows
}
pub(super) fn jump(
    project: &mut ProjectWorkspace,
    origin: &Capture,
    item: &Value,
) -> Result<usize, String> {
    let path = item["path"].as_str().ok_or("Missing source location")?;
    if crate::git::diff_fingerprint(
        &project
            .buffer_or_file_content(path)
            .map_err(|e| e.to_string())?,
    ) != item["contentHash"].as_str().unwrap_or_default()
        || crate::git::diff_fingerprint(
            &project
                .read_file_snapshot(path)
                .map_err(|e| e.to_string())?,
        ) != item["diskHash"].as_str().unwrap_or_default()
    {
        return Err("Target changed. Refresh source locations.".into());
    }
    // Opening another buffer preserves the origin's unsaved contents.
    if project
        .buffer_or_file_content(&origin.path)
        .map_err(|e| e.to_string())?
        != origin.content
    {
        return Err("Origin changed. Request locations again.".into());
    }
    project
        .open_buffer(path, Actor::local())
        .map_err(|e| e.to_string())?;
    let line = item["line"].as_u64().ok_or("Invalid location line")? as u32;
    let column = item["column"].as_u64().ok_or("Invalid location column")? as u32;
    project
        .set_buffer_cursor(path, line, column)
        .map_err(|e| e.to_string())?;
    Ok(project
        .buffers()
        .position(|b| b.path == path)
        .unwrap_or_default())
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn same_named_locations_group_by_file_and_preview_marks_target() {
        let root =
            std::env::temp_dir().join(crate::thread_store::random_id("grouped-locations").unwrap());
        std::fs::create_dir_all(root.join("a")).unwrap();
        std::fs::create_dir_all(root.join("b")).unwrap();
        std::fs::write(root.join("a/service.py"), "one\ntarget_a()\nthree\n").unwrap();
        std::fs::write(root.join("b/service.py"), "one\ntarget_b()\nthree\n").unwrap();
        let ws = crate::workspace::DevelopmentWorkspace::open(&root).unwrap();
        let mut values = Vec::new();
        for index in 0..10 {
            let dir = if index % 2 == 0 { "b" } else { "a" };
            let uri = url::Url::from_file_path(root.join(dir).join("service.py"))
                .unwrap()
                .to_string();
            values.push(json!({"uri":uri,"range":{"start":{"line":1,"character":index % 10}}}));
        }
        let items = rows(ws.project(), &json!(values));
        assert_eq!(items.len(), 10);
        assert!(
            items[..5]
                .iter()
                .all(|row| row.group.as_deref() == Some("a/service.py"))
        );
        assert!(
            items[5..]
                .iter()
                .all(|row| row.group.as_deref() == Some("b/service.py"))
        );
        assert!(
            items[0].detail.lines().any(|line| line.starts_with("›2:")),
            "{}",
            items[0].detail
        );
        assert!(items[0].label.contains("target_a"), "{}", items[0].label);
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn locations_convert_utf16_keep_dirty_buffers_and_refuse_stale_targets() {
        let root = std::env::temp_dir().join(crate::thread_store::random_id("locations").unwrap());
        std::fs::create_dir(&root).unwrap();
        std::fs::write(root.join("a"), "origin").unwrap();
        std::fs::write(root.join("b"), "😀target").unwrap();
        let mut ws = crate::workspace::DevelopmentWorkspace::open(&root).unwrap();
        ws.project_mut().open_buffer("a", Actor::local()).unwrap();
        ws.project_mut()
            .edit_buffer("a", "unsaved origin".into(), Actor::local())
            .unwrap();
        let uri = url::Url::from_file_path(root.join("b"))
            .unwrap()
            .to_string();
        let items = rows(
            ws.project(),
            &json!([{"targetUri":uri,"targetSelectionRange":{"start":{"line":0,"character":2}}}]),
        );
        assert_eq!(items[0].item["column"], 2);
        let capture = Capture {
            path: "a".into(),
            server: String::new(),
            content: "unsaved origin".into(),
            disk: "origin".into(),
            position: crate::development::TextPosition { line: 1, column: 1 },
        };
        jump(ws.project_mut(), &capture, &items[0].item).unwrap();
        assert_eq!(ws.project().buffer("a").unwrap().content, "unsaved origin");
        std::fs::write(root.join("b"), "changed").unwrap();
        assert!(jump(ws.project_mut(), &capture, &items[0].item).is_err());
        std::fs::remove_dir_all(root).unwrap();
    }
}
