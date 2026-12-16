//! Shared team-board data shapes and validation.
//!
//! A board coordinates work on one durable task. Items are deliberately small
//! typed records rather than opaque progress blobs: one owner, one status, one
//! blocked reason and one structured hand-off note.

use serde::{Deserialize, Serialize};
use serde_json::Value;

pub const TEAM_BOARD_ITEM_LIMIT: usize = 64;
pub const TEAM_BOARD_FILE_LIMIT: usize = 16;
const TITLE_LIMIT: usize = 160;
const TEXT_LIMIT: usize = 2_000;
const BLOCKED_LIMIT: usize = 400;
const STATUSES: &[&str] = &[
    "queued",
    "running",
    "blocked",
    "succeeded",
    "failed",
    "cancelled",
];

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TeamHandoffNote {
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub done: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub next: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub files: Vec<String>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TeamBoardItem {
    pub id: String,
    pub owner_marble_id: String,
    pub title: String,
    pub status: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub blocked_on: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub handoff_note: Option<TeamHandoffNote>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TeamBoard {
    pub task_id: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub items: Vec<TeamBoardItem>,
    #[serde(default)]
    pub created_at: u64,
    #[serde(default)]
    pub updated_at: u64,
}

impl TeamHandoffNote {
    pub fn is_empty(&self) -> bool {
        self.done.is_empty() && self.next.is_empty() && self.files.is_empty()
    }
}

impl TeamBoard {
    pub fn new(task_id: &str, now: u64) -> Self {
        Self {
            task_id: task_id.into(),
            items: Vec::new(),
            created_at: now,
            updated_at: now,
        }
    }

    pub fn document(&self) -> Value {
        serde_json::to_value(self).unwrap_or_else(|_| serde_json::json!({}))
    }
}

pub fn valid_status(status: &str) -> bool {
    STATUSES.contains(&status)
}

pub fn clean_title(title: &str) -> String {
    glass_redaction::redact_text(title.trim())
        .chars()
        .take(TITLE_LIMIT)
        .collect()
}

pub fn clean_blocked(text: &str) -> String {
    glass_redaction::redact_text(text.trim())
        .chars()
        .take(BLOCKED_LIMIT)
        .collect()
}

pub fn clean_handoff_note(value: Option<&Value>) -> Result<Option<TeamHandoffNote>, String> {
    let Some(value) = value else {
        return Ok(None);
    };
    let Some(object) = value.as_object() else {
        return Err("handoffNote must be an object".into());
    };
    let text = |key: &str| {
        object
            .get(key)
            .and_then(Value::as_str)
            .map(|text| {
                glass_redaction::redact_text(text.trim())
                    .chars()
                    .take(TEXT_LIMIT)
                    .collect::<String>()
            })
            .unwrap_or_default()
    };
    let files = object
        .get("files")
        .and_then(Value::as_array)
        .map(|files| {
            files
                .iter()
                .filter_map(Value::as_str)
                .map(str::trim)
                .filter(|file| !file.is_empty())
                .take(TEAM_BOARD_FILE_LIMIT)
                .map(|file| {
                    glass_redaction::redact_text(file)
                        .chars()
                        .take(512)
                        .collect::<String>()
                })
                .collect::<Vec<_>>()
        })
        .unwrap_or_default();
    Ok(Some(TeamHandoffNote {
        done: text("done"),
        next: text("next"),
        files,
    }))
}

#[derive(Debug, Default)]
pub struct TeamBoardItemUpdate<'a> {
    pub owner: Option<&'a str>,
    pub title: Option<&'a str>,
    pub status: Option<&'a str>,
    pub blocked_on: Option<&'a str>,
    pub handoff_note: Option<TeamHandoffNote>,
}

pub fn add_item(
    board: &mut TeamBoard,
    owner: &str,
    title: &str,
    now: u64,
) -> Result<usize, String> {
    if board.items.len() >= TEAM_BOARD_ITEM_LIMIT {
        return Err(format!(
            "one team board holds at most {TEAM_BOARD_ITEM_LIMIT} items"
        ));
    }
    let title = clean_title(title);
    if title.is_empty() {
        return Err("title is required".into());
    }
    let owner = owner.trim();
    if owner.is_empty() {
        return Err("owner is required".into());
    }
    let id = format!("board-item-{}", crate::next_request_id());
    board.items.push(TeamBoardItem {
        id,
        owner_marble_id: owner.into(),
        title,
        status: "queued".into(),
        blocked_on: String::new(),
        handoff_note: None,
    });
    board.updated_at = now;
    Ok(board.items.len() - 1)
}

pub fn update_item(
    board: &mut TeamBoard,
    item_id: &str,
    update: TeamBoardItemUpdate<'_>,
    now: u64,
) -> Result<(), String> {
    if let Some(status) = update.status
        && !valid_status(status)
    {
        return Err("unknown board item status".into());
    }
    if let Some(title) = update.title
        && clean_title(title).is_empty()
    {
        return Err("title cannot be empty".into());
    }
    let index = board
        .items
        .iter()
        .position(|item| item.id == item_id)
        .ok_or_else(|| "unknown board item".to_string())?;
    let item = &mut board.items[index];
    if let Some(owner) = update.owner.filter(|owner| !owner.trim().is_empty()) {
        item.owner_marble_id = owner.trim().into();
    }
    if let Some(title) = update.title {
        item.title = clean_title(title);
    }
    if let Some(status) = update.status {
        item.status = status.into();
        if status != "blocked" {
            item.blocked_on.clear();
        }
    }
    if let Some(blocked_on) = update.blocked_on {
        item.blocked_on = clean_blocked(blocked_on);
    }
    if let Some(note) = update.handoff_note {
        item.handoff_note = (!note.is_empty()).then_some(note);
    }
    board.updated_at = now;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn handoff_notes_are_typed_bounded_and_redacted() {
        let note = clean_handoff_note(Some(&json!({
            "done": format!("done {}", "x".repeat(TEXT_LIMIT + 8)),
            "next": "next",
            "files": ["src/a.rs", " ", "src/b.rs"],
        })))
        .unwrap()
        .unwrap();
        assert!(note.done.chars().count() <= TEXT_LIMIT);
        assert_eq!(note.next, "next");
        assert_eq!(note.files, vec!["src/a.rs", "src/b.rs"]);
        assert!(clean_handoff_note(Some(&json!("bad"))).is_err());
    }

    #[test]
    fn board_items_have_one_owner_and_validated_status() {
        let mut board = TeamBoard::new("task-1", 1);
        let index = add_item(&mut board, "lead", "implementation slice", 2).unwrap();
        let id = board.items[index].id.clone();
        assert_eq!(board.items[0].status, "queued");
        assert!(
            update_item(
                &mut board,
                &id,
                TeamBoardItemUpdate {
                    status: Some("blocked"),
                    blocked_on: Some("waiting on review"),
                    ..Default::default()
                },
                3,
            )
            .is_ok()
        );
        assert_eq!(board.items[0].blocked_on, "waiting on review");
        assert!(
            update_item(
                &mut board,
                &id,
                TeamBoardItemUpdate {
                    handoff_note: Some(TeamHandoffNote {
                        done: "done".into(),
                        ..Default::default()
                    }),
                    ..Default::default()
                },
                4,
            )
            .is_ok()
        );
        assert!(board.items[0].handoff_note.is_some());
        assert!(
            update_item(
                &mut board,
                &id,
                TeamBoardItemUpdate {
                    handoff_note: Some(TeamHandoffNote::default()),
                    ..Default::default()
                },
                5,
            )
            .is_ok()
        );
        assert!(board.items[0].handoff_note.is_none());
        assert!(
            update_item(
                &mut board,
                &id,
                TeamBoardItemUpdate {
                    status: Some("bogus"),
                    ..Default::default()
                },
                4,
            )
            .is_err()
        );
    }
}
