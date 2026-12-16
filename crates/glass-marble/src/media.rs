//! Host-mediated Google Drive uploads for large files.
//!
//! Drive session URIs and OAuth access tokens never enter product state,
//! events, transcripts, or errors. Files are streamed in bounded resumable
//! chunks; progress events carry only byte counts, status, and safe metadata.

use crate::attachments::{AttachmentRecord, AttachmentStore};
use crate::connectors::{Connector, canonical_connector_kind};
use crate::events::EventBus;
use crate::state::ProductState;
use crate::store::StateStore;
use crate::tools::ToolScope;
use serde_json::{Value, json};
use std::fs;
use std::io::Read as _;
use std::path::{Component, Path, PathBuf};
use std::time::{Duration, Instant};

pub(crate) const MAX_DRIVE_UPLOAD_BYTES: u64 = 512 * 1024 * 1024;
const DRIVE_UPLOAD_CHUNK_BYTES: usize = 2 * 1024 * 1024;
const MAX_DRIVE_FILE_NAME_CHARS: usize = 256;
const MAX_DRIVE_FOLDER_CHARS: usize = 256;
const MAX_UPLOAD_PATH_CHARS: usize = 4_096;
const MAX_CONNECTOR_CHARS: usize = 200;
const MAX_PROVIDER_RESPONSE_BYTES: u64 = 64 * 1024;
const MAX_PROVIDER_ERROR_CHARS: usize = 400;
const MAX_CHUNK_ATTEMPTS: u32 = 5;
const MAX_SESSION_RESTARTS: u32 = 2;
const REQUEST_TIMEOUT: Duration = Duration::from_secs(120);
const TOTAL_UPLOAD_TIMEOUT: Duration = Duration::from_secs(20 * 60);
const MAX_ACTIVE_OWNER_UPLOADS: usize = 4;
const GOOGLE_RESUMABLE_UPLOAD_URL: &str = "https://www.googleapis.com/upload/drive/v3/files?uploadType=resumable&fields=id,name,mimeType,webViewLink,modifiedTime,size";

#[derive(Debug, Clone)]
enum DriveUploadSource {
    Attachment {
        record: AttachmentRecord,
    },
    WorkspaceFile {
        workspace: PathBuf,
        relative: PathBuf,
        canonical: PathBuf,
    },
}

/// One validated local file and Drive destination. The source path is host
/// state inside this process only; it is never serialized into events or tool
/// results.
#[derive(Debug, Clone)]
pub(crate) struct PreparedDriveUpload {
    pub connector: Connector,
    source: DriveUploadSource,
    pub name: String,
    pub mime_type: String,
    pub folder: Option<String>,
    pub size_bytes: u64,
}

impl PreparedDriveUpload {
    fn open(&self) -> Result<fs::File, String> {
        match &self.source {
            DriveUploadSource::Attachment { record } => {
                // Attachment files are immutable host-owned objects selected by
                // their validated durable record. The caller supplies the store
                // separately, so this branch is opened in `open_with_store`.
                let _ = record;
                Err("attachment uploads require the attachment store".into())
            }
            DriveUploadSource::WorkspaceFile {
                workspace,
                relative,
                canonical,
            } => {
                let resolved = resolve_workspace_file(workspace, relative)?;
                if resolved.canonical != *canonical {
                    return Err("the workspace file changed before upload".into());
                }
                if resolved.size_bytes != self.size_bytes {
                    return Err("the workspace file size changed before upload".into());
                }
                Ok(resolved.file)
            }
        }
    }

    fn open_with_store(&self, store: &StateStore) -> Result<fs::File, String> {
        if let DriveUploadSource::Attachment { record } = &self.source {
            let Some(data_dir) = store.data_dir() else {
                return Err("attachment storage is unavailable".into());
            };
            let attachments = AttachmentStore::new(data_dir.to_path_buf(), None);
            let file = attachments
                .open_read(&record.scope_id, &record.id)
                .map_err(|_| "the attachment could not be opened".to_string())?;
            let size = file
                .metadata()
                .map_err(|_| "the attachment metadata could not be read".to_string())?
                .len();
            if size != self.size_bytes {
                return Err("the attachment size changed before upload".into());
            }
            return Ok(file);
        }
        self.open()
    }
}

#[derive(Debug)]
struct ResolvedWorkspaceFile {
    file: fs::File,
    canonical: PathBuf,
    relative: PathBuf,
    size_bytes: u64,
}

fn valid_clean_text(value: &str, max_chars: usize, label: &str) -> Result<String, String> {
    if value.chars().count() > max_chars {
        return Err(format!("{label} is too long"));
    }
    if value.chars().any(|character| character == '\0') {
        return Err(format!("{label} contains NUL"));
    }
    Ok(value.trim().to_string())
}

fn validate_drive_name(value: &str) -> Result<String, String> {
    let value = valid_clean_text(value, MAX_DRIVE_FILE_NAME_CHARS, "name")?;
    if value.is_empty() {
        return Err("name is required".into());
    }
    if value.chars().any(|character| character.is_control()) {
        return Err("name contains a control character".into());
    }
    Ok(value)
}

fn validate_optional_folder(value: Option<&str>) -> Result<Option<String>, String> {
    let Some(value) = value else {
        return Ok(None);
    };
    let value = valid_clean_text(value, MAX_DRIVE_FOLDER_CHARS, "folder")?;
    if value.is_empty() {
        return Ok(None);
    }
    if value.chars().any(|character| character.is_control()) {
        return Err("folder contains a control character".into());
    }
    Ok(Some(value))
}

fn validate_connector_id(value: &str) -> Result<String, String> {
    let value = valid_clean_text(value, MAX_CONNECTOR_CHARS, "connector")?;
    if value.is_empty() {
        return Err("connector is required".into());
    }
    if value.chars().any(|character| character.is_control()) {
        return Err("connector contains a control character".into());
    }
    Ok(value)
}

fn validate_size(size: u64) -> Result<(), String> {
    if size > MAX_DRIVE_UPLOAD_BYTES {
        return Err("file is larger than the 512 MiB Drive upload limit".into());
    }
    Ok(())
}

pub(crate) fn validate_drive_connector(
    state: &ProductState,
    marble_id: &str,
    connector_id: &str,
) -> Result<Connector, String> {
    let connector_id = validate_connector_id(connector_id)?;
    let connector = state
        .connectors
        .iter()
        .find(|connector| connector.id == connector_id)
        .ok_or_else(|| "unknown connector".to_string())?;
    if connector.marble_id != marble_id {
        return Err("connector belongs to another Marble".into());
    }
    if canonical_connector_kind(&connector.kind) != "googleDrive"
        || connector.transport.kind != "oauth"
    {
        return Err("Drive uploads require a host-managed Google Drive connector".into());
    }
    if !connector.enabled {
        return Err("the Google Drive connector is disabled".into());
    }
    Ok(connector.clone())
}

fn validate_drive_upload_grant(connector: &Connector) -> Result<(), String> {
    if crate::connectors::grant_allows(connector, "send").is_none() {
        return Err("the Google Drive connector requires the `send` grant".into());
    }
    Ok(())
}

fn normalized_relative_path(path: &Path) -> Result<PathBuf, String> {
    let mut normalized = PathBuf::new();
    for component in path.components() {
        match component {
            Component::Normal(part) => normalized.push(part),
            Component::CurDir => {}
            _ => return Err("path must stay inside the workspace".into()),
        }
    }
    if normalized.as_os_str().is_empty() {
        return Err("path is required".into());
    }
    Ok(normalized)
}

fn open_regular_file(path: &Path) -> Result<fs::File, String> {
    let mut options = fs::OpenOptions::new();
    options.read(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt as _;
        options.custom_flags(libc::O_NOFOLLOW);
    }
    options
        .open(path)
        .map_err(|_| "the file could not be opened".to_string())
}

fn resolve_workspace_file(
    workspace: &Path,
    raw_path: &Path,
) -> Result<ResolvedWorkspaceFile, String> {
    let root = workspace
        .canonicalize()
        .map_err(|_| "workspace is unavailable".to_string())?;
    let relative_input = if raw_path.is_absolute() {
        raw_path
            .strip_prefix(&root)
            .map_err(|_| "path must stay inside the workspace".to_string())?
            .to_path_buf()
    } else {
        raw_path.to_path_buf()
    };
    let relative = normalized_relative_path(&relative_input)?;
    let mut current = root.clone();
    let components: Vec<_> = relative.components().collect();
    for (index, component) in components.iter().enumerate() {
        let Component::Normal(part) = component else {
            return Err("path must stay inside the workspace".into());
        };
        current.push(part);
        let metadata =
            fs::symlink_metadata(&current).map_err(|_| "the file does not exist".to_string())?;
        if metadata.file_type().is_symlink() {
            return Err("symlink paths are not allowed".into());
        }
        if index + 1 < components.len() && !metadata.is_dir() {
            return Err("path does not resolve inside a directory".into());
        }
        if index + 1 == components.len() && !metadata.is_file() {
            return Err("path is not a regular file".into());
        }
    }
    let canonical = current
        .canonicalize()
        .map_err(|_| "the file could not be resolved".to_string())?;
    if !canonical.starts_with(&root) {
        return Err("path must stay inside the workspace".into());
    }
    let file = open_regular_file(&current)?;
    let size_bytes = file
        .metadata()
        .map_err(|_| "the file metadata could not be read".to_string())?
        .len();
    validate_size(size_bytes)?;
    Ok(ResolvedWorkspaceFile {
        file,
        canonical,
        relative,
        size_bytes,
    })
}

fn attachment_visible_to_scope(
    state: &ProductState,
    scope: Option<&ToolScope>,
    record: &AttachmentRecord,
) -> bool {
    let Some(scope) = scope else {
        return true;
    };
    record.scope_id == scope.conversation_id
        || state
            .reply_attachments
            .get(&scope.task_id)
            .is_some_and(|attachments| {
                attachments
                    .iter()
                    .any(|attachment| attachment.id == record.id)
            })
}

fn prepare_attachment_source(
    store: &StateStore,
    record: AttachmentRecord,
) -> Result<(DriveUploadSource, u64, String, String), String> {
    let Some(data_dir) = store.data_dir() else {
        return Err("attachment storage is unavailable".into());
    };
    let attachments = AttachmentStore::new(data_dir.to_path_buf(), None);
    let file = attachments
        .open_read(&record.scope_id, &record.id)
        .map_err(|_| "the attachment could not be opened".to_string())?;
    let size = file
        .metadata()
        .map_err(|_| "the attachment metadata could not be read".to_string())?
        .len();
    validate_size(size)?;
    if record.size_bytes != 0 && record.size_bytes != size {
        return Err("the attachment size does not match its durable record".into());
    }
    let name = validate_drive_name(&record.name)?;
    let media_type = if record.media_type.trim().is_empty() {
        "application/octet-stream".to_string()
    } else {
        record.media_type.clone()
    };
    Ok((
        DriveUploadSource::Attachment { record },
        size,
        name,
        media_type,
    ))
}

/// Validate the tool/HTTP input and resolve exactly one local source. Agent
/// callers can only use attachments visible in the calling conversation/task;
/// the owner route is intentionally unscoped because the owner is already the
/// host principal.
pub(crate) fn prepare_drive_upload(
    state: &ProductState,
    store: &StateStore,
    workspace: &Path,
    scope: Option<&ToolScope>,
    marble_id: &str,
    input: &Value,
) -> Result<PreparedDriveUpload, String> {
    let connector = validate_drive_connector(
        state,
        marble_id,
        input["connector"].as_str().unwrap_or_default(),
    )?;
    if scope.is_some() {
        validate_drive_upload_grant(&connector)?;
    }
    let attachment_id = input["attachmentId"].as_str().unwrap_or_default().trim();
    let raw_path = input["path"].as_str().unwrap_or_default();
    if raw_path.chars().count() > MAX_UPLOAD_PATH_CHARS {
        return Err("path is too long".into());
    }
    if raw_path.contains('\0') {
        return Err("path contains NUL".into());
    }
    match (attachment_id.is_empty(), raw_path.trim().is_empty()) {
        (true, true) => return Err("attachmentId or path is required".into()),
        (false, false) => return Err("provide either attachmentId or path, not both".into()),
        _ => {}
    }

    let (source, size_bytes, default_name, mime_type) = if !attachment_id.is_empty() {
        let record = state
            .attachments
            .iter()
            .find(|attachment| attachment.id == attachment_id)
            .cloned()
            .filter(|record| attachment_visible_to_scope(state, scope, record))
            .ok_or_else(|| "unknown attachment".to_string())?;
        prepare_attachment_source(store, record)?
    } else {
        let resolved = resolve_workspace_file(workspace, Path::new(raw_path))?;
        let default_name = resolved
            .canonical
            .file_name()
            .and_then(|name| name.to_str())
            .ok_or_else(|| "the file name is not valid UTF-8".to_string())?
            .to_string();
        (
            DriveUploadSource::WorkspaceFile {
                workspace: workspace
                    .canonicalize()
                    .map_err(|_| "workspace is unavailable".to_string())?,
                relative: resolved.relative.clone(),
                canonical: resolved.canonical.clone(),
            },
            resolved.size_bytes,
            default_name,
            "application/octet-stream".to_string(),
        )
    };

    let name = input["name"]
        .as_str()
        .filter(|name| !name.trim().is_empty())
        .map(validate_drive_name)
        .transpose()?
        .unwrap_or(default_name);
    let folder = validate_optional_folder(input["folder"].as_str())?;
    validate_size(size_bytes)?;
    Ok(PreparedDriveUpload {
        connector,
        source,
        name,
        mime_type,
        folder,
        size_bytes,
    })
}

fn upload_document(
    upload_id: &str,
    prepared: &PreparedDriveUpload,
    status: &str,
    received_bytes: u64,
    file: Option<Value>,
    error: Option<&str>,
) -> Value {
    let mut document = json!({
        "id": upload_id,
        "connectorId": prepared.connector.id,
        "name": prepared.name,
        "receivedBytes": received_bytes,
        "totalBytes": prepared.size_bytes,
        "status": status,
    });
    if let Some(file) = file {
        document["file"] = file;
    }
    if let Some(error) = error {
        document["error"] = json!(error);
    }
    document
}

fn publish_upload(events: &EventBus, conversation_id: &str, task_id: &str, document: Value) {
    events.publish(conversation_id, task_id, "media.upload", document);
}

/// Run one validated Drive upload, emitting bounded `media.upload` progress as
/// bytes become durably committed at the provider. The returned value is the
/// provider file object in the parity-contract shape.
pub(crate) fn run_drive_upload(
    store: &StateStore,
    prepared: PreparedDriveUpload,
    events: &EventBus,
    conversation_id: &str,
    task_id: &str,
    upload_id: &str,
) -> Result<Value, String> {
    publish_upload(
        events,
        conversation_id,
        task_id,
        upload_document(upload_id, &prepared, "running", 0, None, None),
    );
    let mut last_received = 0_u64;
    let result = run_drive_upload_inner(store, &prepared, |received| {
        last_received = received;
        publish_upload(
            events,
            conversation_id,
            task_id,
            upload_document(upload_id, &prepared, "uploading", received, None, None),
        );
    });
    match result {
        Ok(file) => {
            publish_upload(
                events,
                conversation_id,
                task_id,
                upload_document(
                    upload_id,
                    &prepared,
                    "complete",
                    prepared.size_bytes,
                    Some(file.clone()),
                    None,
                ),
            );
            Ok(file)
        }
        Err(error) => {
            publish_upload(
                events,
                conversation_id,
                task_id,
                upload_document(
                    upload_id,
                    &prepared,
                    "failed",
                    last_received,
                    None,
                    Some(&error),
                ),
            );
            Err(error)
        }
    }
}

fn run_drive_upload_inner(
    store: &StateStore,
    prepared: &PreparedDriveUpload,
    progress: impl FnMut(u64),
) -> Result<Value, String> {
    let token = crate::oauth::connector_access_token(store, &prepared.connector)?;
    let mut file = prepared.open_with_store(store)?;
    resumable_upload(
        GOOGLE_RESUMABLE_UPLOAD_URL,
        false,
        &token,
        &mut file,
        prepared,
        progress,
    )
}

fn http_client() -> Result<reqwest::blocking::Client, String> {
    reqwest::blocking::Client::builder()
        .timeout(REQUEST_TIMEOUT)
        .redirect(reqwest::redirect::Policy::none())
        .user_agent("glass-marble")
        .build()
        .map_err(|_| "the Drive HTTP client is unavailable".to_string())
}

fn read_bounded_body(response: &mut reqwest::blocking::Response) -> Vec<u8> {
    let mut bytes = Vec::new();
    let _ = response
        .take(MAX_PROVIDER_RESPONSE_BYTES + 1)
        .read_to_end(&mut bytes);
    bytes.truncate((MAX_PROVIDER_RESPONSE_BYTES + 1) as usize);
    bytes
}

fn provider_rejection(mut response: reqwest::blocking::Response, fallback: &str) -> (String, bool) {
    let status = response.status();
    let bytes = read_bounded_body(&mut response);
    let parsed: Value = serde_json::from_slice(&bytes).unwrap_or_else(|_| json!({}));
    let detail = parsed["error"]["message"]
        .as_str()
        .or_else(|| parsed["message"].as_str())
        .or_else(|| parsed["error_description"].as_str())
        .unwrap_or(fallback);
    let detail = detail
        .chars()
        .take(MAX_PROVIDER_ERROR_CHARS)
        .collect::<String>();
    let redacted = glass_redaction::redact_text(&detail);
    let rate_limited = status.as_u16() == 429
        || (status.as_u16() == 403
            && parsed["error"]["errors"].as_array().is_some_and(|errors| {
                errors.iter().any(|error| {
                    matches!(
                        error["reason"].as_str(),
                        Some("rateLimitExceeded" | "userRateLimitExceeded")
                    )
                })
            }));
    (
        format!("Google Drive rejected the upload ({status}): {redacted}"),
        rate_limited,
    )
}

fn valid_session_url(raw: &str, allow_loopback: bool) -> bool {
    let Ok(url) = url::Url::parse(raw) else {
        return false;
    };
    if url.scheme() != "https" && !(allow_loopback && url.scheme() == "http") {
        return false;
    }
    if !url.username().is_empty() || url.password().is_some() {
        return false;
    }
    let Some(host) = url.host_str() else {
        return false;
    };
    if allow_loopback && matches!(host, "127.0.0.1" | "localhost" | "::1") {
        return true;
    }
    url.scheme() == "https"
        && url.port().is_none()
        && (host == "googleapis.com" || host.ends_with(".googleapis.com"))
}

fn parse_file_response(mut response: reqwest::blocking::Response) -> Result<Value, String> {
    let bytes = read_bounded_body(&mut response);
    serde_json::from_slice(&bytes)
        .map_err(|_| "Google Drive returned an invalid upload response".to_string())
}

fn drive_file_document(
    value: Value,
    fallback_name: &str,
    fallback_size: u64,
) -> Result<Value, String> {
    let id = value["id"]
        .as_str()
        .filter(|id| !id.is_empty() && id.len() <= 512 && !id.chars().any(char::is_control))
        .ok_or_else(|| "Google Drive did not return the uploaded file id".to_string())?;
    let name = value["name"]
        .as_str()
        .filter(|name| {
            !name.is_empty() && name.len() <= 1024 && !name.chars().any(char::is_control)
        })
        .unwrap_or(fallback_name);
    let size = value["size"]
        .as_str()
        .and_then(|size| size.parse::<u64>().ok())
        .or_else(|| value["size"].as_u64())
        .ok_or_else(|| "Google Drive did not return the uploaded file size".to_string())?;
    if size != fallback_size {
        return Err("Google Drive reported a different uploaded file size".into());
    }
    let web_view_link = value["webViewLink"]
        .as_str()
        .filter(|link| link.len() <= 2048 && !link.chars().any(char::is_control))
        .unwrap_or_default();
    Ok(json!({
        "id": id,
        "name": name,
        "size": size,
        "webViewLink": web_view_link,
    }))
}

enum ResumableStatus {
    Incomplete(u64),
    Complete(Value),
    SessionExpired,
    Retryable(String),
    Fatal(String),
}

fn parse_range_offset(response: &reqwest::blocking::Response) -> u64 {
    let Some(range) = response
        .headers()
        .get(reqwest::header::RANGE)
        .and_then(|value| value.to_str().ok())
    else {
        return 0;
    };
    range
        .trim()
        .strip_prefix("bytes=0-")
        .and_then(|end| end.parse::<u64>().ok())
        .map(|end| end.saturating_add(1))
        .unwrap_or(0)
}

fn resumable_response_status(
    response: reqwest::blocking::Response,
    rejection: &str,
) -> ResumableStatus {
    let status = response.status();
    if status.as_u16() == 308 {
        return ResumableStatus::Incomplete(parse_range_offset(&response));
    }
    if status.is_success() {
        return match parse_file_response(response) {
            Ok(file) => ResumableStatus::Complete(file),
            Err(error) => ResumableStatus::Fatal(error),
        };
    }
    if status.as_u16() == 404 {
        return ResumableStatus::SessionExpired;
    }
    let (error, rate_limited) = provider_rejection(response, rejection);
    let retryable = rate_limited || status.is_server_error();
    if retryable {
        ResumableStatus::Retryable(error)
    } else {
        ResumableStatus::Fatal(error)
    }
}

fn query_resumable_status(
    client: &reqwest::blocking::Client,
    session_url: &str,
    total: u64,
) -> ResumableStatus {
    let response = match client
        .put(session_url)
        .header(reqwest::header::CONTENT_LENGTH, "0")
        .header(reqwest::header::CONTENT_RANGE, format!("bytes */{total}"))
        .body(Vec::new())
        .send()
    {
        Ok(response) => response,
        Err(_) => {
            return ResumableStatus::Retryable("the upload connection was interrupted".into());
        }
    };
    resumable_response_status(response, "the upload status was rejected")
}

fn send_chunk(
    client: &reqwest::blocking::Client,
    session_url: &str,
    prepared: &PreparedDriveUpload,
    start: u64,
    bytes: Vec<u8>,
) -> ResumableStatus {
    let end = start + bytes.len() as u64 - 1;
    let length = bytes.len();
    let response = match client
        .put(session_url)
        .header(reqwest::header::CONTENT_TYPE, prepared.mime_type.as_str())
        .header(reqwest::header::CONTENT_LENGTH, length.to_string())
        .header(
            reqwest::header::CONTENT_RANGE,
            format!("bytes {start}-{end}/{}", prepared.size_bytes),
        )
        .body(bytes)
        .send()
    {
        Ok(response) => response,
        Err(_) => {
            return ResumableStatus::Retryable("the upload connection was interrupted".into());
        }
    };
    resumable_response_status(response, "the upload chunk was rejected")
}

fn send_zero_length(
    client: &reqwest::blocking::Client,
    session_url: &str,
    prepared: &PreparedDriveUpload,
) -> ResumableStatus {
    let response = match client
        .put(session_url)
        .header(reqwest::header::CONTENT_LENGTH, "0")
        .header(reqwest::header::CONTENT_TYPE, prepared.mime_type.as_str())
        .header(reqwest::header::CONTENT_RANGE, "bytes */0")
        .body(Vec::new())
        .send()
    {
        Ok(response) => response,
        Err(_) => {
            return ResumableStatus::Retryable("the upload connection was interrupted".into());
        }
    };
    resumable_response_status(response, "the empty upload was rejected")
}

fn retry_delay(attempt: u32) {
    let millis = 200_u64.saturating_mul(1_u64 << attempt.min(3));
    std::thread::sleep(Duration::from_millis(millis));
}

enum SessionStart {
    Started(String),
    Retryable(String),
    Fatal(String),
}

struct ResumableUploadContext<'a> {
    client: &'a reqwest::blocking::Client,
    upload_url: &'a str,
    allow_loopback: bool,
    token: &'a str,
    prepared: &'a PreparedDriveUpload,
    deadline: Instant,
}

impl ResumableUploadContext<'_> {
    fn create_session_once(&self) -> SessionStart {
        let mut metadata = json!({
            "name": self.prepared.name,
            "mimeType": self.prepared.mime_type,
        });
        if let Some(folder) = &self.prepared.folder {
            metadata["parents"] = json!([folder]);
        }
        let response = match self
            .client
            .post(self.upload_url)
            .bearer_auth(self.token)
            .header(
                reqwest::header::CONTENT_TYPE,
                "application/json; charset=UTF-8",
            )
            .header("X-Upload-Content-Type", self.prepared.mime_type.as_str())
            .header(
                "X-Upload-Content-Length",
                self.prepared.size_bytes.to_string(),
            )
            .body(metadata.to_string())
            .send()
        {
            Ok(response) => response,
            Err(_) => return SessionStart::Retryable("Google Drive could not be reached".into()),
        };
        if response.status().as_u16() != 200 {
            let server_error = response.status().is_server_error();
            let (error, rate_limited) =
                provider_rejection(response, "the resumable session was rejected");
            let retryable = rate_limited || server_error;
            return if retryable {
                SessionStart::Retryable(error)
            } else {
                SessionStart::Fatal(error)
            };
        }
        let location = match response
            .headers()
            .get(reqwest::header::LOCATION)
            .and_then(|value| value.to_str().ok())
        {
            Some(location) => location,
            None => {
                return SessionStart::Fatal(
                    "Google Drive did not return a resumable upload session".into(),
                );
            }
        };
        if location.len() > 8_192 || !valid_session_url(location, self.allow_loopback) {
            return SessionStart::Fatal(
                "Google Drive returned an invalid resumable upload session".into(),
            );
        }
        glass_redaction::register_exact_secret(location);
        SessionStart::Started(location.to_string())
    }

    fn start_session(&self) -> Result<String, String> {
        for attempt in 1..=MAX_CHUNK_ATTEMPTS {
            if Instant::now() >= self.deadline {
                return Err("the Drive upload timed out".into());
            }
            match self.create_session_once() {
                SessionStart::Started(location) => return Ok(location),
                SessionStart::Retryable(error) if attempt < MAX_CHUNK_ATTEMPTS => {
                    let _ = error;
                    retry_delay(attempt);
                }
                SessionStart::Retryable(error) | SessionStart::Fatal(error) => return Err(error),
            }
        }
        Err("Google Drive did not start the resumable upload".into())
    }

    fn restart_session(
        &self,
        restarts: &mut u32,
        progress: &mut impl FnMut(u64),
    ) -> Result<String, String> {
        if *restarts >= MAX_SESSION_RESTARTS {
            return Err("the Drive resumable upload session expired repeatedly".into());
        }
        *restarts = restarts.saturating_add(1);
        let session = self.start_session()?;
        // A new session starts with no persisted bytes, even if an expired session
        // had acknowledged progress before it became unusable.
        progress(0);
        Ok(session)
    }

    fn upload_zero_length(
        &self,
        session_url: &mut String,
        restarts: &mut u32,
        progress: &mut impl FnMut(u64),
    ) -> Result<Value, String> {
        for attempt in 1..=MAX_CHUNK_ATTEMPTS {
            if Instant::now() >= self.deadline {
                return Err("the Drive upload timed out".into());
            }
            match send_zero_length(self.client, session_url, self.prepared) {
                ResumableStatus::Complete(file) => {
                    progress(0);
                    return drive_file_document(
                        file,
                        &self.prepared.name,
                        self.prepared.size_bytes,
                    );
                }
                ResumableStatus::SessionExpired => {
                    *session_url = self.restart_session(restarts, progress)?;
                }
                ResumableStatus::Retryable(error) if attempt < MAX_CHUNK_ATTEMPTS => {
                    let _ = error;
                    retry_delay(attempt);
                }
                ResumableStatus::Retryable(error) | ResumableStatus::Fatal(error) => {
                    return Err(error);
                }
                ResumableStatus::Incomplete(_) => {
                    return Err("Google Drive reported a zero-byte upload as incomplete".into());
                }
            }
        }
        Err("Google Drive did not complete the zero-byte upload".into())
    }
}

fn validate_server_offset(server_offset: u64, total: u64) -> Result<u64, String> {
    if server_offset >= total {
        return Err("Google Drive reported inconsistent resumable upload progress".into());
    }
    Ok(server_offset)
}

fn resumable_upload(
    upload_url: &str,
    allow_loopback: bool,
    token: &str,
    file: &mut fs::File,
    prepared: &PreparedDriveUpload,
    mut progress: impl FnMut(u64),
) -> Result<Value, String> {
    use std::io::{Seek as _, SeekFrom};

    let client = http_client()?;
    let context = ResumableUploadContext {
        client: &client,
        upload_url,
        allow_loopback,
        token,
        prepared,
        deadline: Instant::now() + TOTAL_UPLOAD_TIMEOUT,
    };
    let mut session_url = context.start_session()?;
    let mut restarts = 0_u32;
    if prepared.size_bytes == 0 {
        return context.upload_zero_length(&mut session_url, &mut restarts, &mut progress);
    }

    let mut offset = 0_u64;
    while offset < prepared.size_bytes {
        if Instant::now() >= context.deadline {
            return Err("the Drive upload timed out".into());
        }
        let length = (prepared.size_bytes - offset).min(DRIVE_UPLOAD_CHUNK_BYTES as u64) as usize;
        let mut bytes = vec![0_u8; length];
        file.seek(SeekFrom::Start(offset))
            .and_then(|_| file.read_exact(&mut bytes))
            .map_err(|_| "the local file changed during upload".to_string())?;
        let expected_end = offset.saturating_add(bytes.len() as u64);
        let mut attempts = 0_u32;
        loop {
            if Instant::now() >= context.deadline {
                return Err("the Drive upload timed out".into());
            }
            attempts = attempts.saturating_add(1);
            if attempts > MAX_CHUNK_ATTEMPTS {
                return Err(
                    "Google Drive did not accept an upload chunk after bounded retries".into(),
                );
            }
            match send_chunk(&client, &session_url, prepared, offset, bytes.clone()) {
                ResumableStatus::Incomplete(server_offset) => {
                    let server_offset = validate_server_offset(server_offset, prepared.size_bytes)?;
                    if server_offset > expected_end {
                        return Err(
                            "Google Drive reported resumable bytes that were never sent".into()
                        );
                    }
                    if server_offset == expected_end {
                        offset = server_offset;
                        progress(offset);
                        break;
                    }
                    if server_offset != offset {
                        offset = server_offset;
                        progress(offset);
                        break;
                    }
                    retry_delay(attempts);
                }
                ResumableStatus::Complete(file) => {
                    progress(prepared.size_bytes);
                    return drive_file_document(file, &prepared.name, prepared.size_bytes);
                }
                ResumableStatus::SessionExpired => {
                    session_url = context.restart_session(&mut restarts, &mut progress)?;
                    offset = 0;
                    break;
                }
                ResumableStatus::Retryable(error) => {
                    if attempts >= MAX_CHUNK_ATTEMPTS {
                        return Err(error);
                    }
                    match query_resumable_status(&client, &session_url, prepared.size_bytes) {
                        ResumableStatus::Complete(file) => {
                            progress(prepared.size_bytes);
                            return drive_file_document(file, &prepared.name, prepared.size_bytes);
                        }
                        ResumableStatus::Incomplete(server_offset) => {
                            let server_offset =
                                validate_server_offset(server_offset, prepared.size_bytes)?;
                            if server_offset > expected_end {
                                return Err(
                                    "Google Drive reported resumable bytes that were never sent"
                                        .into(),
                                );
                            }
                            if server_offset != offset {
                                offset = server_offset;
                                progress(offset);
                                break;
                            }
                            retry_delay(attempts);
                        }
                        ResumableStatus::SessionExpired => {
                            session_url = context.restart_session(&mut restarts, &mut progress)?;
                            offset = 0;
                            break;
                        }
                        ResumableStatus::Retryable(status_error) => {
                            if attempts >= MAX_CHUNK_ATTEMPTS {
                                return Err(status_error);
                            }
                            retry_delay(attempts);
                        }
                        ResumableStatus::Fatal(error) => return Err(error),
                    }
                }
                ResumableStatus::Fatal(error) => return Err(error),
            }
        }
    }
    Err("Google Drive did not complete the upload".into())
}

pub(crate) fn owner_upload_limit() -> usize {
    MAX_ACTIVE_OWNER_UPLOADS
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::connectors::ConnectorTransport;

    fn drive_connector(marble_id: &str) -> Connector {
        crate::connectors::new_connector(
            marble_id,
            "googleDrive",
            "Drive",
            ConnectorTransport {
                kind: "oauth".into(),
                ..Default::default()
            },
            None,
            None,
        )
    }

    #[test]
    fn drive_connector_requires_exact_owner_kind_and_transport() {
        let mut state = ProductState::default();
        let connector = drive_connector("marble");
        let id = connector.id.clone();
        state.connectors.push(connector);
        assert!(validate_drive_connector(&state, "marble", &id).is_ok());
        assert!(validate_drive_connector(&state, "other", &id).is_err());

        state.connectors[0].kind = "gmail".into();
        assert!(validate_drive_connector(&state, "marble", &id).is_err());
        state.connectors[0].kind = "googleDrive".into();
        state.connectors[0].transport.kind = "stdio".into();
        assert!(validate_drive_connector(&state, "marble", &id).is_err());
    }

    #[test]
    fn attachment_sources_stream_only_attachments_visible_to_the_calling_scope() {
        let root = std::env::temp_dir().join(format!(
            "glass-media-attachment-test-{}",
            crate::next_request_id()
        ));
        let data = root.join("data");
        let workspace = root.join("workspace");
        fs::create_dir_all(&data).unwrap();
        fs::create_dir_all(&workspace).unwrap();
        let attachments = AttachmentStore::new(data.clone(), None);
        let record = attachments
            .save("chat-1", "notes.txt", Some("text/plain"), b"drive bytes", 1)
            .unwrap();
        let mut state = ProductState::default();
        state.attachments.push(record.clone());
        let mut connector = drive_connector("marble");
        connector.grants.push(crate::connectors::ConnectorGrant {
            id: "grant-1".into(),
            scope: "send".into(),
            created_at: 1,
            uses: 0,
            expires_at: None,
        });
        let connector_id = connector.id.clone();
        state.connectors.push(connector);
        let store = StateStore::in_data_dir(&data);
        let scope = ToolScope::new("chat-1", "task-1");
        let input = json!({"connector":connector_id,"attachmentId":record.id});
        let prepared =
            prepare_drive_upload(&state, &store, &workspace, Some(&scope), "marble", &input)
                .unwrap();
        assert_eq!(prepared.size_bytes, 11);
        assert!(matches!(
            prepared.source,
            DriveUploadSource::Attachment { .. }
        ));

        let wrong_scope = ToolScope::new("chat-2", "task-2");
        assert!(
            prepare_drive_upload(
                &state,
                &store,
                &workspace,
                Some(&wrong_scope),
                "marble",
                &input,
            )
            .is_err()
        );
        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn workspace_file_resolution_rejects_traversal_symlinks_and_nonfiles() {
        let root = std::env::temp_dir().join(format!(
            "glass-media-path-test-{}",
            crate::next_request_id()
        ));
        fs::create_dir_all(root.join("dir")).unwrap();
        fs::write(root.join("file.bin"), b"abc").unwrap();
        #[cfg(unix)]
        std::os::unix::fs::symlink(root.join("file.bin"), root.join("link.bin")).unwrap();

        assert!(resolve_workspace_file(&root, Path::new("file.bin")).is_ok());
        assert!(resolve_workspace_file(&root, Path::new("../file.bin")).is_err());
        #[cfg(unix)]
        assert!(resolve_workspace_file(&root, Path::new("link.bin")).is_err());
        assert!(resolve_workspace_file(&root, Path::new("dir")).is_err());
        assert!(resolve_workspace_file(&root, Path::new("missing.bin")).is_err());
        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn session_url_validation_keeps_uploads_on_google_https() {
        assert!(valid_session_url(
            "https://www.googleapis.com/upload/session",
            false
        ));
        assert!(valid_session_url(
            "https://content-upload.googleapis.com/upload/session",
            false
        ));
        assert!(!valid_session_url(
            "http://www.googleapis.com/upload/session",
            false
        ));
        assert!(!valid_session_url(
            "https://attacker.example/upload/session",
            false
        ));
        assert!(!valid_session_url(
            "https://user@www.googleapis.com/upload/session",
            false
        ));
    }

    fn read_test_request(stream: &mut std::net::TcpStream) -> (String, Vec<u8>) {
        use std::io::Read as _;

        let mut bytes = Vec::new();
        let mut chunk = [0_u8; 8192];
        let mut head_end = None;
        let mut content_length = 0_usize;
        loop {
            let count = stream.read(&mut chunk).unwrap();
            if count == 0 {
                break;
            }
            bytes.extend_from_slice(&chunk[..count]);
            if head_end.is_none()
                && let Some(end) = bytes.windows(4).position(|window| window == b"\r\n\r\n")
            {
                head_end = Some(end);
                let head = String::from_utf8_lossy(&bytes[..end]).to_string();
                content_length = head
                    .lines()
                    .find_map(|line| {
                        let (name, value) = line.split_once(':')?;
                        name.eq_ignore_ascii_case("content-length")
                            .then(|| value.trim().parse::<usize>().ok())?
                    })
                    .unwrap_or(0);
            }
            if let Some(end) = head_end
                && bytes.len() >= end + 4 + content_length
            {
                break;
            }
        }
        let head_end = head_end.unwrap();
        (
            String::from_utf8_lossy(&bytes[..head_end]).to_string(),
            bytes[head_end + 4..].to_vec(),
        )
    }

    fn prepared_test_file(root: &Path, name: &str, size_bytes: u64) -> PreparedDriveUpload {
        PreparedDriveUpload {
            connector: drive_connector("marble"),
            source: DriveUploadSource::WorkspaceFile {
                workspace: root.to_path_buf(),
                relative: PathBuf::from(name),
                canonical: root.join(name).canonicalize().unwrap(),
            },
            name: name.into(),
            mime_type: "application/octet-stream".into(),
            folder: None,
            size_bytes,
        }
    }

    fn write_session_response(stream: &mut std::net::TcpStream, session: &str) {
        use std::io::Write as _;

        let response = format!(
            "HTTP/1.1 200 OK\r\nlocation: {session}\r\ncontent-length: 0\r\nconnection: close\r\n\r\n"
        );
        stream.write_all(response.as_bytes()).unwrap();
    }

    fn write_file_response(stream: &mut std::net::TcpStream, size: u64) {
        use std::io::Write as _;

        let body = format!(
            "{{\"id\":\"drive-file\",\"name\":\"file.bin\",\"size\":\"{size}\",\"webViewLink\":\"https://drive.google.com/file\"}}"
        );
        let response = format!(
            "HTTP/1.1 201 Created\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}",
            body.len()
        );
        stream.write_all(response.as_bytes()).unwrap();
    }

    #[test]
    fn resumable_upload_streams_bounded_chunks() {
        use std::io::{Read as _, Write as _};
        use std::net::TcpListener;
        use std::sync::{Arc, Mutex};

        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        let session = format!("{base}/session");
        let ranges = Arc::new(Mutex::new(Vec::new()));
        let ranges_server = ranges.clone();
        let server = std::thread::spawn(move || {
            for index in 0..3 {
                let (mut stream, _) = listener.accept().unwrap();
                let mut bytes = Vec::new();
                let mut chunk = [0_u8; 8192];
                let mut head_end = None;
                let mut content_length = 0_usize;
                loop {
                    let count = stream.read(&mut chunk).unwrap();
                    if count == 0 {
                        break;
                    }
                    bytes.extend_from_slice(&chunk[..count]);
                    if head_end.is_none()
                        && let Some(end) = bytes.windows(4).position(|window| window == b"\r\n\r\n")
                    {
                        head_end = Some(end);
                        let head = String::from_utf8_lossy(&bytes[..end]).to_string();
                        content_length = head
                            .lines()
                            .find_map(|line| {
                                let (name, value) = line.split_once(':')?;
                                name.eq_ignore_ascii_case("content-length")
                                    .then(|| value.trim().parse::<usize>().ok())?
                            })
                            .unwrap_or(0);
                    }
                    if let Some(end) = head_end
                        && bytes.len() >= end + 4 + content_length
                    {
                        break;
                    }
                }
                let head_end = head_end.unwrap();
                let head = String::from_utf8_lossy(&bytes[..head_end]).to_string();
                if index == 0 {
                    assert!(head.starts_with("POST /upload ")); // query string is omitted in this path-style test URL
                    let response = format!(
                        "HTTP/1.1 200 OK\r\nlocation: {session}\r\ncontent-length: 0\r\nconnection: close\r\n\r\n"
                    );
                    stream.write_all(response.as_bytes()).unwrap();
                    continue;
                }
                assert!(head.starts_with("PUT /session"));
                let range = head
                    .lines()
                    .find_map(|line| line.strip_prefix("Content-Range:"))
                    .or_else(|| {
                        head.lines()
                            .find_map(|line| line.strip_prefix("content-range:"))
                    })
                    .unwrap()
                    .trim()
                    .to_string();
                ranges_server.lock().unwrap().push(range.clone());
                if index == 2 {
                    let body = "{\"id\":\"drive-file\",\"name\":\"file.bin\",\"size\":\"2097157\",\"webViewLink\":\"https://drive.google.com/file\"}";
                    let response = format!(
                        "HTTP/1.1 201 Created\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}",
                        body.len()
                    );
                    stream.write_all(response.as_bytes()).unwrap();
                } else {
                    stream
                        .write_all(b"HTTP/1.1 308 Permanent Redirect\r\nrange: bytes=0-2097151\r\ncontent-length: 0\r\nconnection: close\r\n\r\n")
                        .unwrap();
                }
            }
        });

        let root = std::env::temp_dir().join(format!(
            "glass-media-upload-test-{}",
            crate::next_request_id()
        ));
        fs::create_dir_all(&root).unwrap();
        let path = root.join("file.bin");
        let total = DRIVE_UPLOAD_CHUNK_BYTES as u64 + 5;
        fs::write(&path, vec![7_u8; total as usize]).unwrap();
        let mut file = fs::File::open(&path).unwrap();
        let connector = drive_connector("marble");
        let prepared = PreparedDriveUpload {
            connector,
            source: DriveUploadSource::WorkspaceFile {
                workspace: root.clone(),
                relative: PathBuf::from("file.bin"),
                canonical: path.canonicalize().unwrap(),
            },
            name: "file.bin".into(),
            mime_type: "application/octet-stream".into(),
            folder: None,
            size_bytes: total,
        };
        let mut progress = Vec::new();
        let file = resumable_upload(
            &format!("{base}/upload"),
            true,
            "test-token",
            &mut file,
            &prepared,
            |received| progress.push(received),
        )
        .unwrap();
        server.join().unwrap();
        assert_eq!(file["id"], "drive-file");
        assert_eq!(file["size"], total);
        assert_eq!(progress.last(), Some(&total));
        let ranges = ranges.lock().unwrap().clone();
        assert_eq!(
            ranges,
            vec![
                format!("bytes 0-{}/{total}", DRIVE_UPLOAD_CHUNK_BYTES - 1),
                format!("bytes {}-{}/{total}", DRIVE_UPLOAD_CHUNK_BYTES, total - 1),
            ]
        );
        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn resumable_upload_queries_status_and_resumes_from_server_range() {
        use std::io::Write as _;
        use std::net::TcpListener;
        use std::sync::{Arc, Mutex};

        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        let session = format!("{base}/session");
        let ranges = Arc::new(Mutex::new(Vec::new()));
        let ranges_server = ranges.clone();
        let server = std::thread::spawn(move || {
            for index in 0..4 {
                let (mut stream, _) = listener.accept().unwrap();
                let (head, _) = read_test_request(&mut stream);
                match index {
                    0 => {
                        assert!(head.starts_with("POST /upload "));
                        write_session_response(&mut stream, &session);
                    }
                    1 => {
                        assert!(head.starts_with("PUT /session"));
                        let range = head
                            .lines()
                            .find_map(|line| {
                                line.strip_prefix("Content-Range:")
                                    .or_else(|| line.strip_prefix("content-range:"))
                            })
                            .unwrap()
                            .trim()
                            .to_string();
                        ranges_server.lock().unwrap().push(range);
                        stream
                            .write_all(
                                b"HTTP/1.1 500 Internal Server Error\r\ncontent-length: 0\r\nconnection: close\r\n\r\n",
                            )
                            .unwrap();
                    }
                    2 => {
                        assert!(head.starts_with("PUT /session"));
                        let range = head
                            .lines()
                            .find_map(|line| {
                                line.strip_prefix("Content-Range:")
                                    .or_else(|| line.strip_prefix("content-range:"))
                            })
                            .unwrap()
                            .trim()
                            .to_string();
                        ranges_server.lock().unwrap().push(range);
                        // No Range means zero bytes are persisted at the server.
                        stream
                            .write_all(
                                b"HTTP/1.1 308 Permanent Redirect\r\ncontent-length: 0\r\nconnection: close\r\n\r\n",
                            )
                            .unwrap();
                    }
                    _ => {
                        assert!(head.starts_with("PUT /session"));
                        let range = head
                            .lines()
                            .find_map(|line| {
                                line.strip_prefix("Content-Range:")
                                    .or_else(|| line.strip_prefix("content-range:"))
                            })
                            .unwrap()
                            .trim()
                            .to_string();
                        ranges_server.lock().unwrap().push(range);
                        write_file_response(&mut stream, 10);
                    }
                }
            }
        });

        let root = std::env::temp_dir().join(format!(
            "glass-media-upload-retry-test-{}",
            crate::next_request_id()
        ));
        fs::create_dir_all(&root).unwrap();
        let path = root.join("file.bin");
        fs::write(&path, vec![7_u8; 10]).unwrap();
        let mut file = fs::File::open(&path).unwrap();
        let prepared = prepared_test_file(&root, "file.bin", 10);
        let result = resumable_upload(
            &format!("{base}/upload"),
            true,
            "test-token",
            &mut file,
            &prepared,
            |_| {},
        )
        .unwrap();
        server.join().unwrap();
        assert_eq!(result["id"], "drive-file");
        assert_eq!(
            ranges.lock().unwrap().clone(),
            vec!["bytes 0-9/10", "bytes */10", "bytes 0-9/10"]
        );
        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn zero_length_upload_uses_the_exact_empty_resumable_range() {
        use std::net::TcpListener;
        use std::sync::{Arc, Mutex};

        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        let session = format!("{base}/session");
        let ranges = Arc::new(Mutex::new(Vec::new()));
        let ranges_server = ranges.clone();
        let server = std::thread::spawn(move || {
            for index in 0..2 {
                let (mut stream, _) = listener.accept().unwrap();
                let (head, _) = read_test_request(&mut stream);
                if index == 0 {
                    assert!(head.starts_with("POST /upload "));
                    write_session_response(&mut stream, &session);
                } else {
                    assert!(head.starts_with("PUT /session"));
                    let range = head
                        .lines()
                        .find_map(|line| {
                            line.strip_prefix("Content-Range:")
                                .or_else(|| line.strip_prefix("content-range:"))
                        })
                        .unwrap()
                        .trim()
                        .to_string();
                    ranges_server.lock().unwrap().push(range);
                    write_file_response(&mut stream, 0);
                }
            }
        });

        let root = std::env::temp_dir().join(format!(
            "glass-media-upload-empty-test-{}",
            crate::next_request_id()
        ));
        fs::create_dir_all(&root).unwrap();
        let path = root.join("file.bin");
        fs::write(&path, []).unwrap();
        let mut file = fs::File::open(&path).unwrap();
        let prepared = prepared_test_file(&root, "file.bin", 0);
        let result = resumable_upload(
            &format!("{base}/upload"),
            true,
            "test-token",
            &mut file,
            &prepared,
            |_| {},
        )
        .unwrap();
        server.join().unwrap();
        assert_eq!(result["size"], 0);
        assert_eq!(ranges.lock().unwrap().clone(), vec!["bytes */0"]);
        let _ = fs::remove_dir_all(root);
    }
}
