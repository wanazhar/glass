//! Durable shareable Pages owned by Marbles.
//!
//! Page content is product content, not a diagnostic log: the private durable
//! document keeps the exact blocks the owner or Marble wrote. The public shared
//! representation is the only redacting view, and it scrubs credential-shaped
//! strings without exposing transcript or credential material.

use crate::worker::now_millis;
use base64::Engine as _;
use ring::rand::{SecureRandom, SystemRandom};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

pub const PAGE_KIND_REPORT: &str = "report";
pub const PAGE_KIND_DASHBOARD: &str = "dashboard";
pub const PAGE_VISIBILITY_PRIVATE: &str = "private";
pub const PAGE_VISIBILITY_SHARED: &str = "shared";
pub const MAX_PAGES: usize = 200;
pub const MAX_PAGE_TITLE: usize = 200;
pub const MAX_PAGE_BLOCKS: usize = 64;
pub const MAX_PAGE_BLOCK_ID: usize = 120;
pub const MAX_PAGE_BLOCK_DATA_BYTES: usize = 32 * 1024;
pub const MAX_PAGE_BLOCKS_BYTES: usize = 256 * 1024;

/// One typed content block in a Page. `data` stays intentionally generic so
/// reports can carry markdown, chart, metric, table, and image payloads without
/// the host needing to understand every renderer-specific field.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PageBlock {
    pub id: String,
    #[serde(default, rename = "type")]
    pub kind: String,
    #[serde(default)]
    pub data: Value,
}

/// One durable Page. `shareToken` is an opaque public-link capability present
/// only while visibility is shared; it is not a provider credential and is
/// never accepted for any private host route.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Page {
    pub id: String,
    #[serde(default)]
    pub marble_id: String,
    #[serde(default)]
    pub conversation_id: String,
    #[serde(default)]
    pub title: String,
    #[serde(default)]
    pub kind: String,
    #[serde(default)]
    pub blocks: Vec<PageBlock>,
    #[serde(default)]
    pub visibility: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub share_token: Option<String>,
    #[serde(default)]
    pub created_at: u64,
    #[serde(default)]
    pub updated_at: u64,
    #[serde(default)]
    pub revision: u64,
}

impl Page {
    pub fn document(&self) -> Value {
        serde_json::to_value(self).unwrap_or(Value::Null)
    }

    /// List rows omit the potentially large blocks but keep revision and
    /// sharing metadata needed by the owner client.
    pub fn summary(&self) -> Value {
        let mut document = self.document();
        if let Some(object) = document.as_object_mut() {
            object.remove("blocks");
            object.insert("blockCount".into(), json_len(self.blocks.len()));
        }
        document
    }

    /// Public representation for one already-shared page. Credential-shaped
    /// strings are scrubbed here only; the durable private page remains exact.
    pub fn public_document(&self) -> Value {
        let mut document = self.document();
        if let Some(object) = document.as_object_mut() {
            if let Some(title) = object.get("title").and_then(Value::as_str) {
                object.insert(
                    "title".into(),
                    Value::String(glass_redaction::redact_credential_text(title)),
                );
            }
            if let Some(blocks) = object.get_mut("blocks").and_then(Value::as_array_mut) {
                for block in blocks {
                    if let Some(data) = block.get_mut("data") {
                        *data = redact_credential_strings(data);
                    }
                }
            }
        }
        document
    }
}

fn json_len(len: usize) -> Value {
    Value::Number(serde_json::Number::from(len))
}

fn redact_credential_strings(value: &Value) -> Value {
    match value {
        Value::Object(object) => Value::Object(
            object
                .iter()
                .map(|(key, value)| {
                    (
                        glass_redaction::redact_credential_text(key),
                        redact_credential_strings(value),
                    )
                })
                .collect(),
        ),
        Value::Array(values) => {
            Value::Array(values.iter().map(redact_credential_strings).collect())
        }
        Value::String(text) => Value::String(glass_redaction::redact_credential_text(text)),
        other => other.clone(),
    }
}

fn random_urlsafe(bytes: usize) -> Result<String, String> {
    let mut material = vec![0u8; bytes];
    SystemRandom::new()
        .fill(&mut material)
        .map_err(|_| "secure randomness is unavailable".to_string())?;
    Ok(base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(material))
}

fn generate_share_token() -> Result<String, String> {
    random_urlsafe(24)
}

/// Compare public-link capabilities without making the comparison depend on
/// the token bytes. The token is a capability for this one public document only.
pub fn share_token_matches(expected: &str, provided: &str) -> bool {
    let provided = provided.as_bytes();
    let expected = expected.as_bytes();
    if expected.len() != provided.len() {
        return false;
    }
    expected
        .iter()
        .zip(provided)
        .fold(0u8, |difference, (left, right)| difference | (left ^ right))
        == 0
}

fn valid_block_id(id: &str) -> bool {
    !id.is_empty()
        && id.chars().count() <= MAX_PAGE_BLOCK_ID
        && id.chars().all(|character| {
            character.is_ascii_alphanumeric() || matches!(character, '-' | '_' | '.')
        })
}

fn contains_nul(value: &Value) -> bool {
    match value {
        Value::Object(object) => {
            object.keys().any(|key| key.contains('\0')) || object.values().any(contains_nul)
        }
        Value::Array(values) => values.iter().any(contains_nul),
        Value::String(text) => text.contains('\0'),
        _ => false,
    }
}

pub fn validate_page_title(title: &str) -> Result<String, String> {
    if title.chars().count() > MAX_PAGE_TITLE {
        return Err("page title is too long".into());
    }
    if title
        .chars()
        .any(|character| matches!(character, '\0' | '\r' | '\n'))
    {
        return Err("page title contains an unsafe control character".into());
    }
    let title = title.trim();
    if title.is_empty() {
        return Err("page title is required".into());
    }
    Ok(title.to_string())
}

pub fn validate_page_kind(kind: &str) -> Result<String, String> {
    match kind.trim().to_ascii_lowercase().as_str() {
        PAGE_KIND_REPORT => Ok(PAGE_KIND_REPORT.into()),
        PAGE_KIND_DASHBOARD => Ok(PAGE_KIND_DASHBOARD.into()),
        _ => Err("page kind must be report or dashboard".into()),
    }
}

pub fn validate_page_visibility(visibility: &str) -> Result<String, String> {
    match visibility.trim().to_ascii_lowercase().as_str() {
        PAGE_VISIBILITY_PRIVATE => Ok(PAGE_VISIBILITY_PRIVATE.into()),
        PAGE_VISIBILITY_SHARED => Ok(PAGE_VISIBILITY_SHARED.into()),
        _ => Err("page visibility must be private or shared".into()),
    }
}

fn validate_block_data(data: &Value) -> Result<(), String> {
    if !data.is_object() {
        return Err("page block data must be an object".into());
    }
    if contains_nul(data) {
        return Err("page block data contains a NUL character".into());
    }
    let len = serde_json::to_string(data)
        .map_err(|_| "page block data is not serializable".to_string())?
        .len();
    if len > MAX_PAGE_BLOCK_DATA_BYTES {
        return Err("page block data is too large".into());
    }
    Ok(())
}

/// Parse and validate contract blocks. Unknown block fields are rejected so a
/// caller never believes renderer-specific top-level metadata was persisted
/// when the host actually dropped it.
pub fn parse_blocks(value: Option<&Value>) -> Result<Vec<PageBlock>, String> {
    let Some(value) = value else {
        return Ok(Vec::new());
    };
    if value.is_null() {
        return Ok(Vec::new());
    }
    let Some(entries) = value.as_array() else {
        return Err("page blocks must be an array".into());
    };
    if entries.len() > MAX_PAGE_BLOCKS {
        return Err(format!("a page can have at most {MAX_PAGE_BLOCKS} blocks"));
    }
    let mut blocks = Vec::with_capacity(entries.len());
    let mut total_bytes = 0usize;
    for (index, entry) in entries.iter().enumerate() {
        let Some(object) = entry.as_object() else {
            return Err("each page block must be an object".into());
        };
        if object
            .keys()
            .any(|key| !matches!(key.as_str(), "id" | "type" | "data"))
        {
            return Err("page blocks support only id, type, and data".into());
        }
        let kind = match object.get("type").and_then(Value::as_str) {
            Some(kind) => match kind.trim().to_ascii_lowercase().as_str() {
                "markdown" => "markdown",
                "chart" => "chart",
                "metric" => "metric",
                "table" => "table",
                "image" => "image",
                _ => {
                    return Err(
                        "page block type must be markdown, chart, metric, table, or image".into(),
                    );
                }
            },
            None => return Err("page block type is required".into()),
        }
        .to_string();
        let id = match object.get("id") {
            None | Some(Value::Null) => format!("block-{}-{index}", crate::next_request_id()),
            Some(Value::String(id)) => id.trim().to_string(),
            Some(_) => return Err("page block id must be a string".into()),
        };
        if !valid_block_id(&id) {
            return Err("page block id is invalid".into());
        }
        if blocks.iter().any(|block: &PageBlock| block.id == id) {
            return Err("page block ids must be unique".into());
        }
        let data = object
            .get("data")
            .cloned()
            .unwrap_or_else(|| Value::Object(Map::new()));
        validate_block_data(&data)?;
        total_bytes = total_bytes.saturating_add(
            serde_json::to_string(&data)
                .map_err(|_| "page block data is not serializable".to_string())?
                .len(),
        );
        if total_bytes > MAX_PAGE_BLOCKS_BYTES {
            return Err("page blocks are too large".into());
        }
        blocks.push(PageBlock { id, kind, data });
    }
    Ok(blocks)
}

/// Build one validated page. The caller chooses ownership and conversation
/// context; this function only enforces the document contract.
pub fn build_page(
    marble_id: &str,
    conversation_id: &str,
    title: &str,
    kind: &str,
    blocks: Vec<PageBlock>,
    visibility: Option<&str>,
) -> Result<Page, String> {
    let title = validate_page_title(title)?;
    let kind = validate_page_kind(kind)?;
    let visibility = validate_page_visibility(visibility.unwrap_or(PAGE_VISIBILITY_PRIVATE))?;
    let now = now_millis();
    let share_token = if visibility == PAGE_VISIBILITY_SHARED {
        Some(generate_share_token()?)
    } else {
        None
    };
    Ok(Page {
        id: format!("page-{}", crate::next_request_id()),
        marble_id: marble_id.to_string(),
        conversation_id: conversation_id.to_string(),
        title,
        kind,
        blocks,
        visibility,
        share_token,
        created_at: now,
        updated_at: now,
        revision: 1,
    })
}

/// Apply revision-checked fields to one page. Re-sharing after a private
/// interval generates a fresh capability, so old unshared links stay dead.
pub fn apply_update(
    page: &mut Page,
    title: Option<&str>,
    blocks: Option<Vec<PageBlock>>,
    visibility: Option<&str>,
) -> Result<bool, String> {
    let mut updated = page.clone();
    let mut changed = false;
    if let Some(title) = title {
        let title = validate_page_title(title)?;
        if updated.title != title {
            updated.title = title;
            changed = true;
        }
    }
    if let Some(blocks) = blocks
        && updated.blocks != blocks
    {
        updated.blocks = blocks;
        changed = true;
    }
    if let Some(visibility) = visibility {
        let visibility = validate_page_visibility(visibility)?;
        if updated.visibility != visibility {
            updated.visibility = visibility;
            changed = true;
        }
    }
    if updated.visibility == PAGE_VISIBILITY_SHARED {
        if updated.share_token.is_none() {
            updated.share_token = Some(generate_share_token()?);
            changed = true;
        }
    } else if updated.share_token.take().is_some() {
        changed = true;
    }
    if changed {
        updated.updated_at = now_millis();
        updated.revision = updated.revision.saturating_add(1);
        *page = updated;
    }
    Ok(changed)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn pages_validate_blocks_and_preserve_content_exactly() {
        let blocks = parse_blocks(Some(&json!([
            {"id":"intro","type":"markdown","data":{"text":" password: abc123\n"}}
        ])))
        .unwrap();
        assert_eq!(blocks[0].data["text"], " password: abc123\n");
        assert!(parse_blocks(Some(&json!([{"type":"embed","data":{}}]))).is_err());
        assert!(parse_blocks(Some(&json!([{"type":"markdown","data":[]}]))).is_err());
        assert!(
            parse_blocks(Some(
                &json!([{"type":"markdown","data":{"\u{0}key":"value"}}])
            ))
            .is_err()
        );
    }

    #[test]
    fn resharing_rotates_the_public_token() {
        let mut page = build_page(
            "marble",
            "chat-1",
            "Report",
            "report",
            Vec::new(),
            Some("shared"),
        )
        .unwrap();
        let first = page.share_token.clone().unwrap();
        apply_update(&mut page, None, None, Some("private")).unwrap();
        assert!(page.share_token.is_none());
        apply_update(&mut page, None, None, Some("shared")).unwrap();
        let second = page.share_token.clone().unwrap();
        assert_ne!(first, second);
        assert!(share_token_matches(&second, &second));
        assert!(!share_token_matches(&second, &first));
    }

    #[test]
    fn public_pages_redact_credential_shapes_without_touching_private_content() {
        let blocks = parse_blocks(Some(&json!([
            {"id":"intro","type":"markdown","data":{"text":"token=abc123 owner@example.com"}}
        ])))
        .unwrap();
        let page = build_page(
            "marble",
            "chat-1",
            "Report owner@example.com",
            "report",
            blocks,
            Some("shared"),
        )
        .unwrap();
        let private = page.document();
        assert_eq!(
            private["blocks"][0]["data"]["text"],
            "token=abc123 owner@example.com"
        );
        let public = page.public_document();
        assert_eq!(
            public["blocks"][0]["data"]["text"],
            "token=[redacted] owner@example.com"
        );
        assert_eq!(public["title"], "Report owner@example.com");
    }
}
