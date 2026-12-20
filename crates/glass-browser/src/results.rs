//! Bounded, redacted result contracts and local diagnostic artifacts.
//!
//! Agent-facing responses default to [`crate::results::ResponseMode::Minimal`]. Detailed
//! evidence stays in a local result artifact and is referenced by ID.

use crate::protocol::{ErrorPhase, RetryGuidance};
use crate::workspace::ResourceReference;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use std::io::Read;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::SystemTime;

/// Maximum serialized size of one cross-interface provenance record.
pub const MAX_PROVENANCE_BYTES: usize = 8 * 1024;

pub const RESULT_SCHEMA_VERSION: u32 = 1;
const MAX_RESULT_ID_BYTES: usize = 96;
const MAX_RESULT_BYTES: usize = 512 * 1024;
const MAX_DETAIL_BYTES: usize = 256 * 1024;
static RESULT_SEQUENCE: AtomicU64 = AtomicU64::new(1);

/// Agent-facing result detail level.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, clap::ValueEnum, Default)]
#[serde(rename_all = "lowercase")]
pub enum ResponseMode {
    #[default]
    Minimal,
    Normal,
    Diagnostic,
}

/// Whether detailed evidence can be retrieved locally.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DetailAvailability {
    pub result_id: String,
    pub details_available: bool,
    pub details_truncated: bool,
}

/// Canonical operation result before a response mode projection.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct OperationResult {
    pub status: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub execution_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub revision: Option<u64>,
    pub phase: ErrorPhase,
    pub mutation_possible: bool,
    pub retry: RetryGuidance,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub effect: Option<Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub verification: Option<Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub target: Option<Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub policy: Option<Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub details: Option<Value>,
    pub detail_availability: DetailAvailability,
}
/// The interface that produced a result. This closed set prevents arbitrary
/// strings from being mistaken for an authority boundary.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub enum ProvenanceSource {
    #[default]
    Rust,
    Cli,
    Mcp,
    Daemon,
}

/// Bounded provenance shared by CLI, MCP, daemon, and embedding callers.
/// Provenance identifies evidence origin; it never grants mutation authority.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ExperienceProvenance {
    pub source: ProvenanceSource,
    pub authoritative: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub resource_ref: Option<ResourceReference>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub revision: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub observed_at: Option<String>,
}

impl Default for ExperienceProvenance {
    fn default() -> Self {
        Self {
            source: ProvenanceSource::Rust,
            authoritative: false,
            resource_ref: None,
            revision: None,
            observed_at: None,
        }
    }
}

impl ExperienceProvenance {
    pub fn interface(source: ProvenanceSource) -> Self {
        Self {
            source,
            ..Self::default()
        }
    }

    pub fn validate(&self) -> Result<(), ResultStoreError> {
        if let Some(observed_at) = &self.observed_at {
            observed_at
                .parse::<jiff::Timestamp>()
                .map_err(|_| ResultStoreError::InvalidExperienceResult)?;
        }
        let bytes = serde_json::to_vec(self)?;
        if bytes.len() > MAX_PROVENANCE_BYTES {
            return Err(ResultStoreError::TooLarge(
                bytes.len(),
                MAX_PROVENANCE_BYTES,
            ));
        }
        Ok(())
    }
}

/// Shared cross-pillar result envelope used by CLI, MCP, daemon, and Rust
/// callers. Evidence is deliberately represented as JSON so each pillar can
/// contribute its own validated contract without importing transport types.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ExperienceResult {
    pub schema_version: u32,
    pub status: String,
    pub operation: String,
    pub provenance: ExperienceProvenance,
    #[serde(default)]
    pub resource_refs: Vec<ResourceReference>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub workspace: Option<Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub backend: Option<Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub surface: Option<Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub policy: Option<Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub memory: Option<Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub portability: Option<Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub verification: Option<Value>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub workflow_timeline: Vec<Value>,
    pub result: Value,
}

impl ExperienceResult {
    pub fn new(operation: impl Into<String>, status: impl Into<String>, result: Value) -> Self {
        Self {
            schema_version: RESULT_SCHEMA_VERSION,
            status: status.into(),
            operation: operation.into(),
            provenance: ExperienceProvenance::default(),
            resource_refs: Vec::new(),
            workspace: None,
            backend: None,
            surface: None,
            policy: None,
            memory: None,
            portability: None,
            verification: None,
            workflow_timeline: Vec::new(),
            result,
        }
    }

    pub fn with_provenance(mut self, provenance: ExperienceProvenance) -> Self {
        self.provenance = provenance;
        self
    }

    pub fn with_resource_ref(mut self, resource_ref: ResourceReference) -> Self {
        self.resource_refs.push(resource_ref);
        self
    }

    pub fn with_evidence(mut self, field: &str, evidence: Value) -> Self {
        match field {
            "workspace" => self.workspace = Some(evidence),
            "backend" => self.backend = Some(evidence),
            "surface" => self.surface = Some(evidence),
            "policy" => self.policy = Some(evidence),
            "memory" => self.memory = Some(evidence),
            "portability" => self.portability = Some(evidence),
            "verification" => self.verification = Some(evidence),
            _ => {}
        }
        self
    }

    pub fn with_timeline(mut self, timeline: Vec<Value>) -> Self {
        self.workflow_timeline = timeline;
        self
    }

    pub fn validate(&self) -> Result<(), ResultStoreError> {
        if self.schema_version != RESULT_SCHEMA_VERSION
            || self.operation.trim().is_empty()
            || self.status.trim().is_empty()
        {
            return Err(ResultStoreError::InvalidExperienceResult);
        }
        self.provenance.validate()?;
        let bytes = serde_json::to_vec(self)?;
        if bytes.len() > MAX_RESULT_BYTES {
            return Err(ResultStoreError::TooLarge(bytes.len(), MAX_RESULT_BYTES));
        }
        Ok(())
    }
}

impl OperationResult {
    /// Project the same result into the requested bounded response mode.
    pub fn project(&self, mode: ResponseMode) -> Value {
        let mut output = Map::new();
        for key in [
            "status",
            "executionId",
            "revision",
            "phase",
            "mutationPossible",
            "retry",
            "effect",
            "verification",
        ] {
            if let Some(value) = serde_json::to_value(self)
                .ok()
                .and_then(|value| value.get(key).cloned())
            {
                output.insert(key.into(), value);
            }
        }
        if matches!(mode, ResponseMode::Normal | ResponseMode::Diagnostic) {
            for key in ["target", "policy", "detailAvailability"] {
                if let Some(value) = serde_json::to_value(self)
                    .ok()
                    .and_then(|value| value.get(key).cloned())
                {
                    output.insert(key.into(), value);
                }
            }
        }
        if mode == ResponseMode::Diagnostic
            && let Some(details) = &self.details
        {
            output.insert("details".into(), details.clone());
        }
        Value::Object(output)
    }
}

/// Project one serialized result into the bounded agent-facing response modes.
///
/// The complete value is retained by [`ResultStore`]; minimal and normal
/// projections omit only diagnostic-heavy fields and advertise the artifact
/// through `detailAvailability`.
pub fn project_value(mut value: Value, mode: ResponseMode) -> Value {
    if mode != ResponseMode::Diagnostic
        && let Value::Object(object) = &mut value
    {
        object.remove("details");
        if mode == ResponseMode::Minimal {
            for key in ["trace", "diagnostics", "screenshot", "dom", "formValues"] {
                object.remove(key);
            }
        }
    }
    value
}

/// Persist complete details and return the selected bounded projection.
pub fn project_and_store(
    value: Value,
    mode: ResponseMode,
    prefix: &str,
    root: impl Into<PathBuf>,
) -> Result<Value, ResultStoreError> {
    let store = ResultStore::new(root);
    let result_id = ResultStore::next_id(prefix)?;
    let availability = store.save(&result_id, &value)?;
    let mut projected = project_value(value, mode);
    if let Value::Object(object) = &mut projected {
        object.insert(
            "detailAvailability".into(),
            serde_json::to_value(availability)?,
        );
    } else {
        projected = serde_json::json!({
            "result": projected,
            "detailAvailability": availability,
        });
    }
    Ok(projected)
}

/// Stored diagnostic result with a versioned, redacted payload.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ResultArtifact {
    pub schema_version: u32,
    pub result_id: String,
    pub created_at: String,
    pub details_truncated: bool,
    pub details: Value,
}

/// Local bounded result artifact store.
#[derive(Debug, Clone)]
pub struct ResultStore {
    root: PathBuf,
    max_bytes: usize,
}

impl ResultStore {
    pub fn new(root: impl Into<PathBuf>) -> Self {
        Self {
            root: root.into(),
            max_bytes: MAX_RESULT_BYTES,
        }
    }

    pub fn with_max_bytes(mut self, max_bytes: usize) -> Self {
        self.max_bytes = max_bytes.max(1024);
        self
    }

    pub fn root(&self) -> &Path {
        &self.root
    }

    pub fn next_id(prefix: &str) -> Result<String, ResultStoreError> {
        let id = format!(
            "{}_{}_{}",
            sanitize_id(prefix)?,
            jiff::Timestamp::now().as_millisecond(),
            RESULT_SEQUENCE.fetch_add(1, Ordering::Relaxed)
        );
        validate_id(&id)?;
        Ok(id)
    }

    pub fn save(
        &self,
        result_id: &str,
        details: &Value,
    ) -> Result<DetailAvailability, ResultStoreError> {
        validate_id(result_id)?;
        std::fs::create_dir_all(&self.root)?;
        let redacted = redact_value(details);
        let raw = serde_json::to_vec(&redacted)?;
        let (details, details_truncated) = if raw.len() > MAX_DETAIL_BYTES {
            (
                Value::String(String::from("diagnostic details truncated")),
                true,
            )
        } else {
            (redacted, false)
        };
        let artifact = ResultArtifact {
            schema_version: RESULT_SCHEMA_VERSION,
            result_id: result_id.to_string(),
            created_at: jiff::Timestamp::now()
                .display_with_offset(jiff::tz::Offset::UTC)
                .to_string(),
            details_truncated,
            details,
        };
        let bytes = serde_json::to_vec(&artifact)?;
        if bytes.len() > self.max_bytes {
            return Err(ResultStoreError::TooLarge(bytes.len(), self.max_bytes));
        }
        let destination = self.path_for(result_id);
        let temporary = destination.with_extension("json.tmp");
        std::fs::write(&temporary, bytes)?;
        std::fs::rename(&temporary, &destination)?;
        Ok(DetailAvailability {
            result_id: result_id.to_string(),
            details_available: true,
            details_truncated,
        })
    }

    pub fn load(&self, result_id: &str) -> Result<ResultArtifact, ResultStoreError> {
        validate_id(result_id)?;
        let path = self.path_for(result_id);
        let file = std::fs::File::open(path)?;
        let max_bytes = u64::try_from(self.max_bytes).unwrap_or(u64::MAX);
        let file_bytes = file.metadata()?.len();
        if file_bytes > max_bytes {
            return Err(ResultStoreError::TooLarge(
                usize::try_from(file_bytes).unwrap_or(usize::MAX),
                self.max_bytes,
            ));
        }
        let mut bytes = Vec::with_capacity(self.max_bytes.min(4096));
        file.take(max_bytes.saturating_add(1))
            .read_to_end(&mut bytes)?;
        if bytes.len() > self.max_bytes {
            return Err(ResultStoreError::TooLarge(bytes.len(), self.max_bytes));
        }
        let artifact: ResultArtifact = serde_json::from_slice(&bytes)?;
        if artifact.schema_version != RESULT_SCHEMA_VERSION || artifact.result_id != result_id {
            return Err(ResultStoreError::InvalidArtifact(result_id.to_string()));
        }
        Ok(artifact)
    }

    pub fn purge_older_than(&self, age: std::time::Duration) -> Result<usize, ResultStoreError> {
        if !self.root.exists() {
            return Ok(0);
        }
        let cutoff = SystemTime::now()
            .checked_sub(age)
            .unwrap_or(SystemTime::UNIX_EPOCH);
        let mut removed = 0;
        for entry in std::fs::read_dir(&self.root)? {
            let entry = entry?;
            if entry.path().extension().and_then(|value| value.to_str()) != Some("json") {
                continue;
            }
            if entry.metadata()?.modified().unwrap_or(SystemTime::now()) < cutoff {
                std::fs::remove_file(entry.path())?;
                removed += 1;
            }
        }
        Ok(removed)
    }

    fn path_for(&self, result_id: &str) -> PathBuf {
        self.root.join(format!("{result_id}.json"))
    }
}

/// Default local diagnostic artifact directory.
pub fn default_result_store_path() -> PathBuf {
    std::env::var_os("GLASS_CACHE_HOME")
        .or_else(|| std::env::var_os("XDG_CACHE_HOME"))
        .map(PathBuf::from)
        .or_else(dirs::cache_dir)
        .unwrap_or_else(std::env::temp_dir)
        .join("glass")
        .join("results")
}

#[derive(Debug)]
pub enum ResultStoreError {
    InvalidId,
    InvalidArtifact(String),
    InvalidExperienceResult,
    TooLarge(usize, usize),
    Io(std::io::Error),
    Json(serde_json::Error),
}

impl std::fmt::Display for ResultStoreError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::InvalidId => formatter.write_str("invalid result ID"),
            Self::InvalidArtifact(id) => write!(formatter, "result artifact is invalid: {id}"),
            Self::InvalidExperienceResult => formatter.write_str("invalid experience result"),
            Self::TooLarge(actual, limit) => write!(
                formatter,
                "result artifact is {actual} bytes, exceeding the {limit}-byte budget"
            ),
            Self::Io(error) => error.fmt(formatter),
            Self::Json(error) => error.fmt(formatter),
        }
    }
}

impl std::error::Error for ResultStoreError {}

impl From<std::io::Error> for ResultStoreError {
    fn from(error: std::io::Error) -> Self {
        Self::Io(error)
    }
}

impl From<serde_json::Error> for ResultStoreError {
    fn from(error: serde_json::Error) -> Self {
        Self::Json(error)
    }
}

fn sanitize_id(value: &str) -> Result<String, ResultStoreError> {
    if value.is_empty() || value.len() > MAX_RESULT_ID_BYTES {
        return Err(ResultStoreError::InvalidId);
    }
    let sanitized = value
        .chars()
        .map(|character| {
            if character.is_ascii_alphanumeric() || character == '-' {
                character
            } else {
                '_'
            }
        })
        .collect::<String>();
    validate_id(&sanitized)?;
    Ok(sanitized)
}

fn validate_id(value: &str) -> Result<(), ResultStoreError> {
    if value.is_empty()
        || value.len() > MAX_RESULT_ID_BYTES
        || value == "."
        || value == ".."
        || value.contains('/')
        || value.contains('\\')
        || value.chars().any(char::is_whitespace)
    {
        return Err(ResultStoreError::InvalidId);
    }
    Ok(())
}

fn redact_value(value: &Value) -> Value {
    match value {
        Value::Object(object) => {
            let mut result = Map::new();
            for (key, value) in object {
                if is_sensitive_key(key) {
                    result.insert(key.clone(), Value::String("[REDACTED]".into()));
                } else {
                    result.insert(key.clone(), redact_value(value));
                }
            }
            Value::Object(result)
        }
        Value::Array(values) => Value::Array(values.iter().map(redact_value).collect()),
        other => other.clone(),
    }
}

fn is_sensitive_key(key: &str) -> bool {
    let key = key.to_ascii_lowercase();
    [
        "cookie",
        "cookies",
        "authorization",
        "headers",
        "password",
        "payment",
        "typedformvalues",
        "formvalues",
        "screenshot",
        "dom",
        "console",
        "network",
    ]
    .iter()
    .any(|sensitive| key.contains(sensitive))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn response_modes_preserve_recovery_fields_and_bound_details() {
        let result = OperationResult {
            status: "indeterminate".into(),
            execution_id: Some("run_1".into()),
            revision: Some(4),
            phase: ErrorPhase::PostDispatch,
            mutation_possible: true,
            retry: RetryGuidance {
                classification: crate::protocol::RetryClassification::UnsafeUntilReconciled,
                recommended_operation: "recover_run".into(),
            },
            effect: Some(serde_json::json!({"observed": false})),
            verification: None,
            target: Some(serde_json::json!({"id": "submit"})),
            policy: Some(serde_json::json!({"allowed": true})),
            details: Some(serde_json::json!({"trace": [1, 2, 3]})),
            detail_availability: DetailAvailability {
                result_id: "run_1".into(),
                details_available: true,
                details_truncated: false,
            },
        };
        assert!(result.project(ResponseMode::Minimal)["retry"].is_object());
        assert!(
            result
                .project(ResponseMode::Minimal)
                .get("details")
                .is_none()
        );
        assert!(result.project(ResponseMode::Normal)["target"].is_object());
        assert!(result.project(ResponseMode::Diagnostic)["details"].is_object());
    }

    #[test]
    fn result_store_redacts_and_round_trips_atomically() {
        let root = std::env::temp_dir().join(format!("glass-results-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let store = ResultStore::new(&root);
        let availability = store
            .save(
                "run_1",
                &serde_json::json!({"cookie": "secret", "nested": {"password": "secret"}, "value": 3}),
            )
            .unwrap();
        assert!(availability.details_available);
        let artifact = store.load("run_1").unwrap();
        assert_eq!(artifact.details["cookie"], "[REDACTED]");
        assert_eq!(artifact.details["nested"]["password"], "[REDACTED]");
        assert_eq!(artifact.details["value"], 3);
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn result_store_load_refuses_oversized_files_before_parsing() {
        let root = std::env::temp_dir().join(format!(
            "glass-results-size-{}-{}",
            std::process::id(),
            RESULT_SEQUENCE.fetch_add(1, Ordering::Relaxed)
        ));
        std::fs::create_dir_all(&root).unwrap();
        let store = ResultStore::new(&root).with_max_bytes(1024);
        let path = store.path_for("run_oversized");
        let original = vec![b' '; 1025];
        std::fs::write(&path, &original).unwrap();

        let error = store.load("run_oversized").unwrap_err();
        assert!(matches!(error, ResultStoreError::TooLarge(1025, 1024)));
        assert_eq!(std::fs::read(&path).unwrap(), original);
        let _ = std::fs::remove_dir_all(root);
    }
}
