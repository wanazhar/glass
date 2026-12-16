//! Thread-scoped attachments: upload validation, workspace storage, multimodal
//! turn projection, and deletion cleanup.
//!
//! Images are magic-byte verified and passed inline to vision-capable `glass-core`
//! sessions via `TurnInput.images` when within the runtime frame budget, while
//! every attachment is also stored in the thread's workspace directory so agents
//! can inspect PDFs, documents, and large files with workspace tools.

use base64::Engine as _;
use glass_runtime_client::protocol::{ContextBlock, ImageInput};
use serde::{Deserialize, Serialize};
use std::fs;
use std::path::{Path, PathBuf};

/// Maximum attachments accepted on a single message (matches Core's 4-image limit).
pub const MAX_ATTACHMENTS_PER_MESSAGE: usize = 4;
/// Maximum stored bytes for an image attachment (8 MiB).
pub const MAX_IMAGE_BYTES: usize = 8 * 1024 * 1024;
/// Maximum stored bytes for a non-image file attachment (16 MiB).
pub const MAX_FILE_BYTES: usize = 16 * 1024 * 1024;
/// Maximum encoded base64 size per inline image sent in a runtime JSON-RPC frame
/// (Core enforces 512 KiB encoded per image and 1 MiB total frame).
pub const MAX_INLINE_IMAGE_BASE64_BYTES: usize = 512 * 1024;
/// Total encoded image base64 budget across one turn's JSON-RPC frame.
pub const MAX_INLINE_IMAGES_TOTAL_BASE64_BYTES: usize = 768 * 1024;
/// Maximum inline UTF-8 preview bytes added as a `ContextBlock::Resource`.
pub const MAX_TEXT_PREVIEW_BYTES: usize = 16 * 1024;
/// Workspace directory name holding thread-scoped attachment copies.
pub const WORKSPACE_ATTACHMENTS_DIR: &str = ".marble-attachments";

/// Durable metadata for one uploaded attachment.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AttachmentRecord {
    pub id: String,
    pub scope_id: String,
    pub name: String,
    pub media_type: String,
    pub size_bytes: u64,
    pub is_image: bool,
    /// Workspace-relative path for agent tool access (e.g. `.marble-attachments/<scope>/<file>`).
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub workspace_path: String,
    pub created_at: u64,
}

impl AttachmentRecord {
    /// API path clients use to fetch this attachment's raw bytes.
    pub fn url(&self) -> String {
        format!("/api/attachments/{}/{}", self.scope_id, self.id)
    }
}

/// Validation or storage error with machine-readable code and human message.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AttachmentError {
    pub status: u16,
    pub code: &'static str,
    pub message: String,
}

impl AttachmentError {
    fn bad_request(code: &'static str, message: impl Into<String>) -> Self {
        Self {
            status: 400,
            code,
            message: message.into(),
        }
    }

    fn too_large(message: impl Into<String>) -> Self {
        Self {
            status: 413,
            code: "attachment_too_large",
            message: message.into(),
        }
    }

    fn io(message: impl Into<String>) -> Self {
        Self {
            status: 500,
            code: "attachment_storage_failed",
            message: message.into(),
        }
    }
}

/// Validate a scope identifier (`conversation_id`, `thread_id`, or `"pending"`).
pub fn valid_scope_id(scope: &str) -> bool {
    !scope.is_empty()
        && scope.len() <= 128
        && scope
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.'))
        && !scope.contains("..")
}

/// Validate an attachment identifier.
pub fn valid_attachment_id(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= 128
        && id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_'))
}

/// Sanitize a user-supplied filename into a safe single path component.
pub fn sanitize_filename(name: &str) -> String {
    let base = Path::new(name)
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("attachment");
    let cleaned: String = base
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '_') {
                c
            } else {
                '_'
            }
        })
        .take(96)
        .collect();
    let trimmed = cleaned.trim_matches(|c| c == '.' || c == '_');
    if trimmed.is_empty() {
        "attachment".to_string()
    } else {
        trimmed.to_string()
    }
}

/// Detect supported image media type from magic bytes.
pub fn detect_image_media_type(bytes: &[u8]) -> Option<&'static str> {
    if bytes.len() >= 8 && bytes.starts_with(&[0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A]) {
        return Some("image/png");
    }
    if bytes.len() >= 3 && bytes.starts_with(&[0xFF, 0xD8, 0xFF]) {
        return Some("image/jpeg");
    }
    if bytes.len() >= 6 && (bytes.starts_with(b"GIF87a") || bytes.starts_with(b"GIF89a")) {
        return Some("image/gif");
    }
    if bytes.len() >= 12 && &bytes[0..4] == b"RIFF" && &bytes[8..12] == b"WEBP" {
        return Some("image/webp");
    }
    None
}

fn is_allowed_text_extension(name: &str) -> bool {
    let ext = Path::new(name)
        .extension()
        .and_then(|e| e.to_str())
        .map(|e| e.to_ascii_lowercase());
    matches!(
        ext.as_deref(),
        Some(
            "txt"
                | "md"
                | "markdown"
                | "json"
                | "csv"
                | "tsv"
                | "xml"
                | "html"
                | "htm"
                | "css"
                | "yaml"
                | "yml"
                | "toml"
                | "ini"
                | "cfg"
                | "conf"
                | "log"
                | "rs"
                | "swift"
                | "py"
                | "js"
                | "jsx"
                | "ts"
                | "tsx"
                | "go"
                | "java"
                | "kt"
                | "c"
                | "h"
                | "cc"
                | "cpp"
                | "hpp"
                | "rb"
                | "sh"
                | "bash"
                | "zsh"
                | "sql"
                | "graphql"
                | "proto"
                | "diff"
                | "patch"
        )
    )
}

/// Validate attachment bytes, infer canonical `(media_type, is_image)`, and enforce size limits.
pub fn validate_attachment(
    name: &str,
    declared_media_type: Option<&str>,
    bytes: &[u8],
) -> Result<(String, bool), AttachmentError> {
    if bytes.is_empty() {
        return Err(AttachmentError::bad_request(
            "empty_attachment",
            format!("{name} is empty."),
        ));
    }

    if let Some(image_type) = detect_image_media_type(bytes) {
        if bytes.len() > MAX_IMAGE_BYTES {
            return Err(AttachmentError::too_large(format!(
                "{name} exceeds the 8 MiB image limit."
            )));
        }
        return Ok((image_type.to_string(), true));
    }

    if bytes.len() > MAX_FILE_BYTES {
        return Err(AttachmentError::too_large(format!(
            "{name} exceeds the 16 MiB file limit."
        )));
    }

    // PDF magic bytes.
    if bytes.starts_with(b"%PDF-") {
        return Ok(("application/pdf".to_string(), false));
    }

    let declared = declared_media_type
        .unwrap_or_default()
        .split(';')
        .next()
        .unwrap_or_default()
        .trim()
        .to_ascii_lowercase();

    // Reject image declarations whose bytes do not match a supported image format.
    if declared.starts_with("image/") {
        return Err(AttachmentError::bad_request(
            "unsupported_attachment_type",
            format!("{name} is not a supported image format (PNG, JPEG, WebP, or GIF)."),
        ));
    }

    let text_like_mime = declared.starts_with("text/")
        || matches!(
            declared.as_str(),
            "application/json" | "application/xml" | "application/javascript"
        );
    let looks_utf8_text = std::str::from_utf8(bytes).is_ok() && !bytes.contains(&0);

    if looks_utf8_text && (text_like_mime || is_allowed_text_extension(name) || declared.is_empty())
    {
        let canonical = if !declared.is_empty() && text_like_mime {
            declared
        } else if name.to_ascii_lowercase().ends_with(".json") {
            "application/json".to_string()
        } else if name.to_ascii_lowercase().ends_with(".md") {
            "text/markdown".to_string()
        } else if name.to_ascii_lowercase().ends_with(".csv") {
            "text/csv".to_string()
        } else {
            "text/plain".to_string()
        };
        return Ok((canonical, false));
    }

    Err(AttachmentError::bad_request(
        "unsupported_attachment_type",
        format!(
            "{name} is not a supported attachment type. Supported: PNG, JPEG, WebP, GIF, PDF, and UTF-8 text or code files."
        ),
    ))
}

/// On-disk attachment store backed by the host data directory and workspace root.
#[derive(Debug, Clone)]
pub struct AttachmentStore {
    data_root: PathBuf,
    workspace_root: Option<PathBuf>,
}

impl AttachmentStore {
    pub fn new(data_root: PathBuf, workspace_root: Option<PathBuf>) -> Self {
        Self {
            data_root,
            workspace_root,
        }
    }

    fn scope_dir(&self, scope_id: &str) -> PathBuf {
        self.data_root.join("attachments").join(scope_id)
    }

    fn workspace_scope_dir(&self, scope_id: &str) -> Option<PathBuf> {
        self.workspace_root
            .as_ref()
            .map(|root| root.join(WORKSPACE_ATTACHMENTS_DIR).join(scope_id))
    }

    /// Save validated attachment bytes into canonical storage and the thread workspace.
    pub fn save(
        &self,
        scope_id: &str,
        raw_name: &str,
        declared_media_type: Option<&str>,
        bytes: &[u8],
        now_ms: u64,
    ) -> Result<AttachmentRecord, AttachmentError> {
        if !valid_scope_id(scope_id) {
            return Err(AttachmentError::bad_request(
                "invalid_scope",
                "Invalid attachment scope.",
            ));
        }
        let safe_name = sanitize_filename(raw_name);
        let (media_type, is_image) = validate_attachment(&safe_name, declared_media_type, bytes)?;
        let id = format!("att-{}", crate::next_request_id());

        let dir = self.scope_dir(scope_id);
        fs::create_dir_all(&dir).map_err(|e| AttachmentError::io(e.to_string()))?;
        let canonical_path = dir.join(&id);
        fs::write(&canonical_path, bytes).map_err(|e| AttachmentError::io(e.to_string()))?;

        let workspace_path = if let Some(ws_dir) = self.workspace_scope_dir(scope_id) {
            fs::create_dir_all(&ws_dir).map_err(|e| AttachmentError::io(e.to_string()))?;
            let ws_filename = format!("{id}-{safe_name}");
            let ws_file = ws_dir.join(&ws_filename);
            fs::write(&ws_file, bytes).map_err(|e| AttachmentError::io(e.to_string()))?;
            format!("{WORKSPACE_ATTACHMENTS_DIR}/{scope_id}/{ws_filename}")
        } else {
            String::new()
        };

        Ok(AttachmentRecord {
            id,
            scope_id: scope_id.to_string(),
            name: safe_name,
            media_type,
            size_bytes: bytes.len() as u64,
            is_image,
            workspace_path,
            created_at: now_ms,
        })
    }

    /// Open raw attachment bytes from canonical storage without following a
    /// final symlink. Large host-side consumers stream from this handle rather
    /// than loading the whole attachment into memory.
    pub fn open_read(&self, scope_id: &str, id: &str) -> std::io::Result<fs::File> {
        if !valid_scope_id(scope_id) || !valid_attachment_id(id) {
            return Err(std::io::Error::new(
                std::io::ErrorKind::InvalidInput,
                "invalid attachment id",
            ));
        }
        let path = self.scope_dir(scope_id).join(id);
        let metadata = fs::symlink_metadata(&path)?;
        if metadata.file_type().is_symlink() || !metadata.is_file() {
            return Err(std::io::Error::new(
                std::io::ErrorKind::InvalidInput,
                "attachment is not a regular file",
            ));
        }
        let mut options = fs::OpenOptions::new();
        options.read(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt as _;
            options.custom_flags(libc::O_NOFOLLOW);
        }
        options.open(path)
    }

    /// Read raw attachment bytes from canonical storage.
    pub fn read_bytes(&self, scope_id: &str, id: &str) -> std::io::Result<Vec<u8>> {
        use std::io::Read as _;
        let mut bytes = Vec::new();
        self.open_read(scope_id, id)?.read_to_end(&mut bytes)?;
        Ok(bytes)
    }

    /// Resolve a workspace-relative attachment path safely inside `self.workspace_root`,
    /// refusing any traversal or symlink component so host copies never escape workspace isolation.
    fn safe_workspace_target(&self, workspace_path: &str, create_dirs: bool) -> Option<PathBuf> {
        use std::path::Component;

        let ws_root = self.workspace_root.as_ref()?;
        let rel = Path::new(workspace_path);
        let mut parts = Vec::new();
        for comp in rel.components() {
            match comp {
                Component::Normal(seg) => parts.push(seg),
                _ => return None,
            }
        }
        if parts.len() < 2 || parts[0] != WORKSPACE_ATTACHMENTS_DIR {
            return None;
        }
        if create_dirs && !ws_root.exists() {
            fs::create_dir_all(ws_root).ok()?;
        }
        let canonical_root = fs::canonicalize(ws_root).ok()?;
        let mut cur = canonical_root.clone();
        for dir_seg in &parts[..parts.len() - 1] {
            cur.push(dir_seg);
            match fs::symlink_metadata(&cur) {
                Ok(meta) => {
                    if meta.file_type().is_symlink() || !meta.is_dir() {
                        return None;
                    }
                }
                Err(err) if err.kind() == std::io::ErrorKind::NotFound && create_dirs => {
                    fs::create_dir(&cur).ok()?;
                }
                Err(_) => return None,
            }
        }
        let canonical_parent = fs::canonicalize(&cur).ok()?;
        if !canonical_parent.starts_with(&canonical_root) {
            return None;
        }
        let target = canonical_parent.join(parts[parts.len() - 1]);
        if let Ok(meta) = fs::symlink_metadata(&target)
            && meta.file_type().is_symlink()
        {
            return None;
        }
        Some(target)
    }

    /// Remove a single attachment (both canonical copy and workspace copy).
    pub fn delete_one(&self, record: &AttachmentRecord) {
        if valid_scope_id(&record.scope_id) && valid_attachment_id(&record.id) {
            let _ = fs::remove_file(self.scope_dir(&record.scope_id).join(&record.id));
        }
        if let Some(target) = self.safe_workspace_target(&record.workspace_path, false) {
            let _ = fs::remove_file(target);
        }
    }

    /// Remove only the workspace mirror of a single attachment (leaving canonical storage untouched).
    pub fn delete_workspace_copy(&self, record: &AttachmentRecord) {
        if let Some(target) = self.safe_workspace_target(&record.workspace_path, false) {
            let _ = fs::remove_file(target);
        }
    }

    /// Remove all attachments belonging to a deleted conversation or thread (A10).
    pub fn delete_scope(&self, scope_id: &str) {
        if !valid_scope_id(scope_id) {
            return;
        }
        let dir = self.scope_dir(scope_id);
        if dir.exists() {
            let _ = fs::remove_dir_all(&dir);
        }
        if let Some(ws_dir) = self.workspace_scope_dir(scope_id)
            && ws_dir.exists()
        {
            let _ = fs::remove_dir_all(&ws_dir);
        }
    }

    /// Project attachments into `glass-core` `TurnInput` (`images` + `context` blocks + prompt note).
    pub fn project_for_turn(
        &self,
        attachments: &[AttachmentRecord],
        allow_inline_images: bool,
    ) -> (Vec<ImageInput>, Vec<ContextBlock>, Option<String>) {
        let mut images = Vec::new();
        let mut context = Vec::new();
        let mut summary_lines = Vec::new();
        let mut total_image_b64 = 0usize;

        for record in attachments.iter().take(MAX_ATTACHMENTS_PER_MESSAGE) {
            let bytes = self.read_bytes(&record.scope_id, &record.id).ok();
            if let Some(raw) = bytes.as_deref()
                && let Some(target) = self.safe_workspace_target(&record.workspace_path, true)
                && !target.exists()
            {
                use std::io::Write as _;
                if let Ok(mut file) = fs::OpenOptions::new()
                    .write(true)
                    .create_new(true)
                    .open(&target)
                {
                    let _ = file.write_all(raw);
                }
            }
            let path_note = if !record.workspace_path.is_empty() {
                format!(" (workspace path: {})", record.workspace_path)
            } else {
                String::new()
            };

            if record.is_image {
                let mut sent_inline = false;
                if allow_inline_images && let Some(raw) = bytes.as_deref() {
                    let encoded = base64::engine::general_purpose::STANDARD.encode(raw);
                    if encoded.len() <= MAX_INLINE_IMAGE_BASE64_BYTES
                        && total_image_b64 + encoded.len() <= MAX_INLINE_IMAGES_TOTAL_BASE64_BYTES
                    {
                        total_image_b64 += encoded.len();
                        images.push(ImageInput {
                            media_type: record.media_type.clone(),
                            data: encoded,
                        });
                        sent_inline = true;
                    }
                }
                let delivery = if sent_inline {
                    "attached inline as image"
                } else {
                    "saved in workspace (too large for inline frame)"
                };
                summary_lines.push(format!(
                    "- Image `{}` ({}, {} bytes, {}){}",
                    record.name, record.media_type, record.size_bytes, delivery, path_note
                ));
            } else {
                let preview = bytes
                    .as_deref()
                    .and_then(|raw| std::str::from_utf8(raw).ok())
                    .map(|text| {
                        if text.len() <= MAX_TEXT_PREVIEW_BYTES {
                            text.to_string()
                        } else {
                            let mut end = MAX_TEXT_PREVIEW_BYTES;
                            while end > 0 && !text.is_char_boundary(end) {
                                end -= 1;
                            }
                            format!(
                                "{}\n[truncated — read full file from workspace]",
                                &text[..end]
                            )
                        }
                    });
                let uri = if !record.workspace_path.is_empty() {
                    format!("file:///{}", record.workspace_path)
                } else {
                    format!("attachment://{}", record.name)
                };
                let resource_text = match preview {
                    Some(text) => text,
                    None => format!(
                        "Binary document `{}` ({}, {} bytes). Read it from workspace path `{}` using your tools.",
                        record.name, record.media_type, record.size_bytes, record.workspace_path
                    ),
                };
                context.push(ContextBlock::Resource {
                    uri,
                    text: resource_text,
                });
                summary_lines.push(format!(
                    "- File `{}` ({}, {} bytes){}",
                    record.name, record.media_type, record.size_bytes, path_note
                ));
            }
        }

        let note = if summary_lines.is_empty() {
            None
        } else {
            Some(format!("User attachments:\n{}", summary_lines.join("\n")))
        };

        (images, context, note)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const TINY_PNG: &[u8] = &[
        0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A, 0x00, 0x00, 0x00, 0x0D, b'I', b'H', b'D',
        b'R', 0x00, 0x00, 0x00, 0x01, 0x00, 0x00, 0x00, 0x01, 0x08, 0x02, 0x00, 0x00, 0x00, 0x90,
        0x77, 0x53, 0xDE,
    ];

    fn temp_dir(label: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "glass-marble-att-{label}-{}",
            crate::next_request_id()
        ));
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn link_preview_scope_can_store_an_image() {
        let data = temp_dir("link-preview");
        let store = AttachmentStore::new(data.clone(), None);
        let record = store
            .save(
                "link-preview",
                "preview.png",
                Some("image/png"),
                TINY_PNG,
                1_000,
            )
            .unwrap();
        assert_eq!(record.scope_id, "link-preview");
        assert!(record.is_image);
        assert_eq!(
            store.read_bytes("link-preview", &record.id).unwrap(),
            TINY_PNG
        );
        let _ = fs::remove_dir_all(data);
    }

    #[test]
    fn validates_png_pdf_text_and_rejects_empty_oversize_and_binary() {
        assert_eq!(
            validate_attachment("photo.png", Some("image/png"), TINY_PNG).unwrap(),
            ("image/png".to_string(), true)
        );
        assert_eq!(
            validate_attachment("report.pdf", Some("application/pdf"), b"%PDF-1.7\nhello").unwrap(),
            ("application/pdf".to_string(), false)
        );
        assert_eq!(
            validate_attachment("notes.md", Some("text/markdown"), b"# Notes\nhello").unwrap(),
            ("text/markdown".to_string(), false)
        );
        assert_eq!(
            validate_attachment("empty.txt", Some("text/plain"), b"")
                .unwrap_err()
                .code,
            "empty_attachment"
        );
        assert_eq!(
            validate_attachment("fake.png", Some("image/png"), b"not a png")
                .unwrap_err()
                .code,
            "unsupported_attachment_type"
        );
        assert_eq!(
            validate_attachment(
                "bin.exe",
                Some("application/octet-stream"),
                &[0x00, 0x01, 0x02]
            )
            .unwrap_err()
            .code,
            "unsupported_attachment_type"
        );
        let huge = vec![b'a'; MAX_FILE_BYTES + 1];
        assert_eq!(
            validate_attachment("huge.txt", Some("text/plain"), &huge)
                .unwrap_err()
                .code,
            "attachment_too_large"
        );
    }

    #[test]
    fn save_project_and_delete_scope_cleans_data_and_workspace() {
        let data = temp_dir("data");
        let ws = temp_dir("ws");
        let store = AttachmentStore::new(data.clone(), Some(ws.clone()));

        let img = store
            .save("chat-1", "diagram.png", Some("image/png"), TINY_PNG, 1000)
            .unwrap();
        let pdf = store
            .save(
                "chat-1",
                "spec.pdf",
                Some("application/pdf"),
                b"%PDF-1.7\n%test",
                1001,
            )
            .unwrap();

        assert!(img.is_image);
        assert!(!pdf.is_image);
        assert!(ws.join(&img.workspace_path).exists());
        assert!(ws.join(&pdf.workspace_path).exists());

        let (images, context, note) = store.project_for_turn(&[img.clone(), pdf.clone()], true);
        assert_eq!(images.len(), 1);
        assert_eq!(images[0].media_type, "image/png");
        assert_eq!(context.len(), 1);
        let note = note.expect("attachment summary note");
        assert!(note.contains("diagram.png"));
        assert!(note.contains("spec.pdf"));
        assert!(note.contains(&pdf.workspace_path));

        store.delete_scope("chat-1");
        assert!(store.read_bytes("chat-1", &img.id).is_err());
        assert!(!ws.join(&img.workspace_path).exists());
        assert!(!ws.join(&pdf.workspace_path).exists());

        let _ = fs::remove_dir_all(&data);
        let _ = fs::remove_dir_all(&ws);
    }

    #[cfg(unix)]
    #[test]
    fn project_for_turn_refuses_symlink_escape_outside_workspace() {
        let data = temp_dir("sym-data");
        let upload_ws = temp_dir("sym-upload-ws");
        let chat_ws = temp_dir("sym-chat-ws");
        let outside = temp_dir("sym-outside");

        let upload_store = AttachmentStore::new(data.clone(), Some(upload_ws.clone()));
        let img = upload_store
            .save("draft", "photo.png", Some("image/png"), TINY_PNG, 1000)
            .unwrap();

        // Simulate an agent replacing `.marble-attachments` with a symlink outside the workspace.
        std::os::unix::fs::symlink(&outside, chat_ws.join(WORKSPACE_ATTACHMENTS_DIR)).unwrap();

        let chat_store = AttachmentStore::new(data.clone(), Some(chat_ws.clone()));
        let _ = chat_store.project_for_turn(std::slice::from_ref(&img), true);

        // Nothing may be created inside `outside`.
        assert!(
            fs::read_dir(&outside).unwrap().next().is_none(),
            "host must not follow workspace symlinks when mirroring attachments"
        );

        // Also test normal mirroring + delete_workspace_copy cleanup.
        let clean_ws = temp_dir("sym-clean-ws");
        let clean_store = AttachmentStore::new(data.clone(), Some(clean_ws.clone()));
        let _ = clean_store.project_for_turn(std::slice::from_ref(&img), true);
        assert!(clean_ws.join(&img.workspace_path).exists());

        clean_store.delete_workspace_copy(&img);
        assert!(!clean_ws.join(&img.workspace_path).exists());
        assert!(upload_store.read_bytes(&img.scope_id, &img.id).is_ok());

        let _ = fs::remove_dir_all(&data);
        let _ = fs::remove_dir_all(&upload_ws);
        let _ = fs::remove_dir_all(&chat_ws);
        let _ = fs::remove_dir_all(&clean_ws);
        let _ = fs::remove_dir_all(&outside);
    }
}
