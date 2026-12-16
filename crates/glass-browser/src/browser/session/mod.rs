//! Browser session management.
//!
//! The [`CdpBrowserSession`] struct orchestrates a single browser session:
//! launching or attaching to Chrome, managing CDP connections, routing
//! operations to the active page target and frame, and providing the
//! high-level API for navigation, interaction, observation, and more.
//!
//! Submodules implement specific capabilities:
//! - **action**: clicks, typing, keyboard, scroll, drag
//! - **batch**: ordered batch operations with policy pre-flight
//! - **checkpoint**: cross-process session checkpoint export/import
//! - **clipboard**: system clipboard read/write
//! - **diagnostic**: scoped diagnostic evidence collection
//! - **dialog**: JavaScript dialog handling
//! - **diff**: accessibility tree diffing
//! - **download**: scoped download lifecycle management
//! - **emulation**: PDF generation, geolocation, timezone override
//! - **fill**: high-level multi-field form filling
//! - **frame**: frame tree discovery and selection
//! - **har**: network recording (HAR-like capture)
//! - **intercept**: CDP Fetch domain request interception
//! - **locator**: element resolution with fallback chains
//! - **navigate**: page navigation and page metadata
//! - **evaluate**: policy-gated JavaScript evaluation
//! - **observe**: compact page observation
//! - **popup**: popup window click and witness tracking
//! - **retry**: retry policies for transport/CDP errors
//! - **storage**: cookies, localStorage, sessionStorage
//! - **target**: page target discovery, selection, creation
//! - **targets**: parallel multi-target operations
//! - **topology**: bounded topology projections for recovery diagnostics
//! - **visual**: screenshots, visual capture, screencast
//! - **wait**: page wait conditions and lifecycle detection
//! - **webauthn**: virtual WebAuthn authenticator

use base64::Engine;
use base64::engine::general_purpose::STANDARD;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::{BTreeMap, HashMap, HashSet, VecDeque};
use std::error::Error;
use std::path::{Path, PathBuf};
use std::sync::{
    Arc,
    atomic::{AtomicBool, AtomicU8, AtomicU64, Ordering},
};
use std::time::{Duration, Instant};
use sysinfo::{Pid, ProcessesToUpdate, System};
use tokio::sync::Mutex;

use super::cdp::CdpClient;
use super::chrome::{
    ChromeProcess, PortLaunchLock, check_chrome_health, get_browser_ws_url, get_ws_url,
    is_port_occupied, launch_chrome_with_viewport, resolve_chrome_path,
};
use super::dom::{
    CompactInteractiveElement, CompactRanking, DomNode, parse_accessibility_tree, parse_dom_tree,
};
use super::mouse::{MouseEngine, Point};
use super::policy::{BrowserPolicy, PolicyCapability, PolicyError};
use super::profile::{ProfileLock, ProfileManager};

mod classification;
pub use classification::{
    PageClassification, PageState, PageStateEvidence, PageStateLandmark, PageStateNextStep,
    classify_compact_observation, classify_page_state,
};
mod types;
pub use agent::{
    ActAndVerifyResult, ExtractionField, ExtractionKind, FindTargetResult, InspectPageResult,
    RecoverRunResult, StructuredExtractionLimits, StructuredExtractionProvenance,
    StructuredExtractionRecord, StructuredExtractionRequest, StructuredExtractionResult,
    recover_run,
};
#[cfg(feature = "native-engine")]
pub(crate) use agent::{
    extract_structured_from_observation, extraction_request_requires_sensitive_access,
};
pub use authoring::{
    WORKFLOW_AUTHORING_SCHEMA_VERSION, WorkflowAuthoringDocument, WorkflowAuthoringFormat,
    WorkflowCompileError, WorkflowDiagnostic, WorkflowDiagnosticSeverity, WorkflowDiff,
    WorkflowDiffChange, WorkflowDiffChangeKind, WorkflowDiffRisk, WorkflowPreview,
    WorkflowPreviewStep, WorkflowRecordingEvent, WorkflowRecordingSession, analyze_workflow,
    compile_workflow, compile_workflow_json, compile_workflow_yaml, diff_workflows,
    format_workflow_yaml, preview_workflow, record_semantic_events,
};
pub use consent::ConsentDismissalOutcome;
pub use diff::{AccessibilityDiff, DiffChange, DiffElement, diff_accessibility};
pub use emulation::{GeoLocation, NetworkConditions, PdfOptions};
pub use fill::{FillFieldResult, FillFormOutcome};
pub use har::{NetworkEntry, NetworkRecorder, NetworkRecording};
pub use identity::{AgentIdentity, SignedHttpRequest};
#[cfg(feature = "native-engine")]
pub(crate) use intent::intent_resolution_id;
pub use intent::{
    ExcludedIntentCandidate, FingerprintInvalidation, INTENT_RESOLUTION_SCHEMA_VERSION,
    IntentConfidence, IntentConstraintSuggestion, IntentConstraints, IntentEvidence,
    IntentEvidenceCategory, IntentPolicyDecision, IntentResolutionError, IntentScope,
    NormalizedSemanticIntent, SemanticIntentAction, SemanticIntentCandidate,
    SemanticIntentExecutionRequest, SemanticIntentExecutionResult, SemanticIntentExecutionStatus,
    SemanticIntentPurpose, SemanticIntentRequest, SemanticIntentResult, SemanticResolution,
    SemanticResolutionPolicy, SemanticTargetFingerprint, normalize_intent, resolve_intent,
    resolve_intent_with_historical_matches, target_fingerprint_digest,
};
pub use intercept::{InterceptGuard, RequestPattern};
pub use knowledge::{
    KNOWLEDGE_SCHEMA_VERSION, KnowledgeAssessment, KnowledgeAssessmentSignal,
    KnowledgeAssessmentStatus, KnowledgeBackendCapability, KnowledgeBackendKind,
    KnowledgeBackendProvenance, KnowledgeConfidence, KnowledgeCurrentValidation,
    KnowledgeCurrentValidationStatus, KnowledgeEmbeddingProvider, KnowledgeEvidenceQuality,
    KnowledgeGraph, KnowledgeGraphEdge, KnowledgeGraphNode, KnowledgeGraphNodeKind,
    KnowledgeGraphTraversal, KnowledgeInvalidation, KnowledgeLearningPolicy,
    KnowledgeLearningRequest, KnowledgeLearningResult, KnowledgeLifecycleEvent,
    KnowledgeLookupContext, KnowledgeLookupOptions, KnowledgeMemoryInfluence,
    KnowledgeObservationMode, KnowledgeObservationReport, KnowledgePortability,
    KnowledgeProfileScope, KnowledgeRecord, KnowledgeRecordBuildOptions, KnowledgeRecordKind,
    KnowledgeRejectionReason, KnowledgeRetrievalCandidate, KnowledgeRetrievalExplanation,
    KnowledgeRetrievalQuery, KnowledgeRetrievalReport, KnowledgeRetrievalSignal,
    KnowledgeRetrievalSignalKind, KnowledgeScope, KnowledgeScopeSelector, KnowledgeSignalKind,
    KnowledgeSource, KnowledgeStoreSnapshot, KnowledgeSurfaceCoverage, KnowledgeSurfaceKind,
    KnowledgeSurfaceProvenance, KnowledgeUnderstandingLevel, KnowledgeValidationError,
    KnowledgeVerifiedWorkflowEvidence, MAX_KNOWLEDGE_RECORDS,
};
pub use knowledge_store::{
    DEFAULT_KNOWLEDGE_STORE_BYTES, KnowledgePurgeResult, KnowledgeStore, KnowledgeStoreChange,
    KnowledgeStoreError, KnowledgeStoreLimits, KnowledgeStoreStats, default_knowledge_store_path,
    default_knowledge_store_path_for_workspace,
};
pub use retry::{RetryPolicy, RetryPredicate};
pub(crate) use semantic::{
    MAX_LABEL_BYTES, MAX_ROLE_BYTES, bounded_semantic_text, find_region_node,
};
pub use semantic::{
    MAX_SEMANTIC_SCROLL_TARGETS, SEMANTIC_OBSERVATION_SCHEMA_VERSION, SemanticAccessibilityNode,
    SemanticChangeKind, SemanticChangeSet, SemanticConfidence, SemanticContinuity,
    SemanticExpansionHandle, SemanticObservation, SemanticObservationError,
    SemanticObservationLevel, SemanticObservationLimits, SemanticPage, SemanticPageKind,
    SemanticRegion, SemanticRegionChange, SemanticRegionKind, SemanticRouteIdentity,
    SemanticScrollTarget, SemanticStructuredRecord, SemanticTarget, SemanticTargetChange,
    SemanticViewport,
};
pub use snapshot::{
    SESSION_SNAPSHOT_SCHEMA_VERSION, SessionSnapshot, SessionSnapshotDiff, SessionSnapshotStore,
    default_session_snapshot_path,
};
pub use task::{
    TaskExecutionReceipt, TaskExecutionResult, TaskPostconditionReceipt, TaskStepResult,
};
pub use types::*;
pub use webauthn::{WebAuthnGuard, WebAuthnOptions};
mod action;
mod agent;
mod authoring;
mod batch;
mod checkpoint;
mod clipboard;
mod consent;
mod control;
pub(crate) use control::{BrowserControlPlane, ControlLanePolicyInput};
mod diagnostic;
mod dialog;
mod diff;
mod download;
mod emulation;
mod evaluate;
mod fill;
mod frame;
mod har;
mod identity;
mod intent;
mod intercept;
mod knowledge;
mod knowledge_store;
mod locator;
mod navigate;
pub use navigate::NavigationControlOutcome;
pub(crate) use navigate::{
    NavigationExecution, NavigationReadiness, NavigationReadinessPhase, NavigationReadinessStatus,
};

mod observe;
mod polite;
pub(crate) use polite::{PoliteNavigationClassification, classify_polite_navigation_error};
mod popup;
mod retry;
mod semantic;
mod snapshot;
pub mod storage;
mod task;
pub use storage::{Cookie, StorageEntry, StorageItems};
mod target;
mod targets;
mod topology;
mod visual;
mod wait;
mod webauthn;
mod workflow;
pub(crate) use workflow::MAX_WORKFLOW_SOURCE_BYTES;
pub use workflow::{
    WORKFLOW_SCHEMA_VERSION, WorkflowBranchDecision, WorkflowBudgets, WorkflowCheckpoint,
    WorkflowCheckpointPage, WorkflowCheckpointStep, WorkflowDefinition, WorkflowDraft,
    WorkflowDraftStep, WorkflowInput, WorkflowIntentEvidence, WorkflowIntentStep, WorkflowOutput,
    WorkflowOutputDeclaration, WorkflowOutputEvidence, WorkflowOutputSource, WorkflowRecordedRoute,
    WorkflowRecordedSemantic, WorkflowRecordedTarget, WorkflowRecorder,
    WorkflowRecordingConfidence, WorkflowResumeError, WorkflowResumePlan, WorkflowRunResult,
    WorkflowRunStatus, WorkflowStep, WorkflowStepRecord, WorkflowStepState, WorkflowTerminalProof,
    WorkflowTrace, WorkflowTraceEvent, WorkflowTransactionClass, WorkflowValidationError,
    WorkflowValueType,
};
#[allow(private_interfaces)]
pub struct CdpBrowserSession {
    pub(crate) cdp: CdpClient,
    pub(crate) chrome: Option<ChromeProcess>,
    pub(crate) endpoint_port: u16,
    pub(crate) disposable_profile: Option<DisposableProfileDir>,
    pub(crate) launched_incognito_context_id: Option<String>,
    pub(crate) profile: String,
    pub(crate) _profile_lock: Option<ProfileLock>,
    pub(crate) interaction_mode: InteractionMode,
    pub(crate) user_agent_original: Mutex<Option<String>>,
    pub(crate) polite_last_request: Mutex<Option<tokio::time::Instant>>,
    pub(crate) mouse: MouseEngine,
    pub(crate) pointer: Mutex<Option<Point>>,
    pub(crate) page_revision: Arc<AtomicU64>,
    pub(crate) execution_sequence: AtomicU64,
    pub(crate) observation_cache: Mutex<Option<CachedObservation>>,
    pub(crate) accessibility_cache: Mutex<Option<CachedAccessibilityTree>>,
    pub(crate) observation_context: Arc<Mutex<Option<CachedObservationContext>>>,
    pub(crate) network_wait_leases: Arc<Mutex<NetworkLeaseState>>,
    pub(crate) diagnostic_leases: Arc<Mutex<DiagnosticLeaseState>>,
    pub(crate) download_scope: Arc<Mutex<()>>,
    pub(crate) download_sequence: AtomicU64,
    pub(crate) topology: Arc<Mutex<TopologyRegistry>>,
    pub(crate) popup_click_scope: Mutex<()>,
    pub(crate) file_chooser_interception: AtomicBool,
    pub(crate) file_choosers: Arc<Mutex<HashMap<String, OpenFileChooser>>>,
    pub(crate) upload_root: PathBuf,
    pub(crate) policy: BrowserPolicy,
    pub(crate) policy_interception: Option<PolicyInterception>,
    pub(crate) control_plane: Option<BrowserControlPlane>,
    pub(crate) audit_log: std::sync::Mutex<VecDeque<AuditEntry>>,
    pub(crate) audit_sequence: AtomicU64,
    pub(crate) audit_enabled: bool,
    pub(crate) startup_diagnostics: StartupDiagnostics,
    pub(crate) lifecycle_phases: AtomicU8,
    pub(crate) browser_ws_url: Option<String>,
    pub(crate) reconnect_state: std::sync::Mutex<ReconnectState>,
}

struct CachedObservation {
    revision: u64,
    context: CompactPageContext,
}

#[derive(Clone, Debug)]
pub(crate) struct OpenFileChooser {
    pub(crate) backend_node_id: Option<i64>,
    pub(crate) multiple: bool,
}

struct CachedAccessibilityTree {
    target_id: String,
    frame_id: String,
    revision: u64,
    tree: Value,
}

struct CachedObservationContext {
    target_id: String,
    session_id: Option<String>,
    frame_id: String,
    context_id: i64,
}

type PausedPolicyRequests = Arc<Mutex<HashSet<(Option<String>, String)>>>;

fn record_policy_event_lag(lagged_events: &AtomicU64, count: u64) {
    let mut total = lagged_events.load(Ordering::Relaxed);
    loop {
        let next = total.saturating_add(count);
        match lagged_events.compare_exchange_weak(total, next, Ordering::Relaxed, Ordering::Relaxed)
        {
            Ok(_) => break,
            Err(observed) => total = observed,
        }
    }
}

fn record_policy_event_receiver_error(
    error: tokio::sync::broadcast::error::RecvError,
    lagged_events: &AtomicU64,
) -> Option<u64> {
    match error {
        tokio::sync::broadcast::error::RecvError::Lagged(count) => {
            record_policy_event_lag(lagged_events, count);
            Some(count)
        }
        tokio::sync::broadcast::error::RecvError::Closed => None,
    }
}

type DocumentPolicyDenials = Arc<Mutex<BTreeMap<(Option<String>, String), PolicyError>>>;

struct PolicyInterception {
    cdp: CdpClient,
    sessions: Arc<Mutex<HashSet<String>>>,
    paused: PausedPolicyRequests,
    last_denial: Arc<Mutex<Option<PolicyError>>>,
    document_denials: DocumentPolicyDenials,
    lagged_events: Arc<AtomicU64>,
    worker: tokio::task::JoinHandle<()>,
}

impl PolicyInterception {
    async fn start(
        cdp: CdpClient,
        policy: BrowserPolicy,
        initial_session: String,
        topology: Arc<Mutex<TopologyRegistry>>,
    ) -> BrowserResult<Self> {
        let mut events = cdp.subscribe_events_with_params();
        let sessions = Arc::new(Mutex::new(HashSet::from([initial_session.clone()])));
        let paused = Arc::new(Mutex::new(HashSet::new()));
        let last_denial = Arc::new(Mutex::new(None));
        let document_denials = Arc::new(Mutex::new(BTreeMap::new()));
        let lagged_events = Arc::new(AtomicU64::new(0));
        let worker_cdp = cdp.clone();
        let worker_sessions = Arc::clone(&sessions);
        let worker_paused = Arc::clone(&paused);
        let worker_denial = Arc::clone(&last_denial);
        let worker_documents = Arc::clone(&document_denials);
        let worker_lagged_events = Arc::clone(&lagged_events);
        let worker_topology = Arc::clone(&topology);
        let worker = tokio::spawn(async move {
            loop {
                let event = match events.recv().await {
                    Ok(event) => event,
                    Err(error) => {
                        match record_policy_event_receiver_error(error, &worker_lagged_events) {
                            Some(count) => {
                                tracing::warn!(
                                    dropped_events = count,
                                    "browser policy interception event stream lagged"
                                );
                                continue;
                            }
                            None => break,
                        }
                    }
                };
                if event.method == "Target.attachedToTarget" {
                    if let Some(session_id) = event.params["sessionId"].as_str() {
                        let info = &event.params["targetInfo"];
                        let in_scope = if info["type"].as_str() == Some("page") {
                            let target_id = info["targetId"].as_str().unwrap_or_default();
                            let opener_id = info["openerId"].as_str();
                            let mut topology = worker_topology.lock().await;
                            scoped_target_allowed(&mut topology, target_id, opener_id)
                        } else {
                            true
                        };
                        if in_scope {
                            arm_or_resume_policy_target(
                                &worker_cdp,
                                session_id,
                                &worker_sessions,
                                &worker_denial,
                            )
                            .await;
                        }
                    }
                    continue;
                }
                if event.method != "Fetch.requestPaused" {
                    continue;
                }
                let Some(request_id) = event.params["requestId"].as_str() else {
                    continue;
                };
                let request_id = request_id.to_string();
                let key = (event.session_id.clone(), request_id.clone());
                worker_paused.lock().await.insert(key.clone());
                let url = event.params["request"]["url"].as_str().unwrap_or_default();
                let decision = policy.require_url(url).await;
                let (method, params) = match decision {
                    Ok(_) => (
                        "Fetch.continueRequest",
                        serde_json::json!({"requestId": &request_id}),
                    ),
                    Err(error) => {
                        if event.params["resourceType"] == "Document"
                            && let Some(frame) = event.params["frameId"].as_str()
                        {
                            let mut denials = worker_documents.lock().await;
                            if denials.len() >= 128 {
                                denials.pop_first();
                            }
                            denials.insert((event.session_id.clone(), frame.to_owned()), error);
                        }
                        (
                            "Fetch.failRequest",
                            serde_json::json!({
                                "requestId": &request_id,
                                "errorReason": "BlockedByClient"
                            }),
                        )
                    }
                };
                let _ = match event.session_id.as_deref() {
                    Some(session_id) => {
                        worker_cdp
                            .send_to_session(session_id, method, Some(params))
                            .await
                    }
                    None => worker_cdp.send(method, Some(params)).await,
                };
                worker_paused.lock().await.remove(&key);
            }
        });
        if let Err(error) = enable_fetch_for(&cdp, &initial_session).await {
            worker.abort();
            return Err(error);
        }
        Ok(Self {
            cdp,
            sessions,
            paused,
            last_denial,
            document_denials,
            lagged_events,
            worker,
        })
    }

    async fn take_denial(&self) -> Option<PolicyError> {
        self.take_navigation_denial(
            self.cdp.current_session_id(),
            self.cdp.active_frame().as_deref(),
        )
        .await
    }

    async fn take_navigation_denial(
        &self,
        session: Option<String>,
        frame: Option<&str>,
    ) -> Option<PolicyError> {
        if let Some(error) = self.last_denial.lock().await.take() {
            return Some(error);
        }
        let frame = frame?;
        self.document_denials
            .lock()
            .await
            .remove(&(session, frame.to_owned()))
    }

    fn take_lagged_events(&self) -> u64 {
        self.lagged_events.swap(0, Ordering::Relaxed)
    }

    async fn shutdown(self) {
        for (session_id, request_id) in self.paused.lock().await.clone() {
            let params = Some(serde_json::json!({
                "requestId": request_id,
                "errorReason": "Aborted"
            }));
            let _ = match session_id.as_deref() {
                Some(session_id) => {
                    self.cdp
                        .send_to_session(session_id, "Fetch.failRequest", params)
                        .await
                }
                None => self.cdp.send("Fetch.failRequest", params).await,
            };
        }
        for session_id in self.sessions.lock().await.clone() {
            let _ = disable_fetch_for(&self.cdp, Some(&session_id)).await;
        }
        self.worker.abort();
    }
}

/// A unique user-data directory owned by an incognito Glass session.
///
/// Chrome still receives `--incognito`; the fresh directory also prevents it
/// from inheriting a user's default browser profile or leaving state behind
/// after a normal Glass shutdown.
#[derive(Debug)]
struct DisposableProfileDir {
    path: PathBuf,
}

fn startup_elapsed_ms(started: Instant) -> u64 {
    started
        .elapsed()
        .as_millis()
        .min(MAX_STARTUP_DIAGNOSTIC_MS as u128) as u64
}
const DISPOSABLE_OWNER_FILE: &str = ".glass-owner.json";
const DISPOSABLE_CLEANUP_BATCH: usize = 1024;

#[derive(Debug, Serialize, Deserialize)]
struct DisposableProfileOwner {
    pid: u32,
    process_start: u64,
}

impl DisposableProfileDir {
    fn create() -> BrowserResult<Self> {
        static NEXT_DISPOSABLE_PROFILE: AtomicU64 = AtomicU64::new(0);

        let root = std::env::temp_dir().join("glass");
        std::fs::create_dir_all(&root)?;
        Self::cleanup_abandoned(&root)?;
        let pid = std::process::id();
        let process_start = process_start_identity(pid)
            .ok_or("could not determine Glass process start identity")?;
        for _ in 0..32 {
            let sequence = NEXT_DISPOSABLE_PROFILE.fetch_add(1, Ordering::Relaxed);
            let nonce = format!(
                "{}-{}-{sequence}",
                std::process::id(),
                chrono::Utc::now().timestamp_nanos_opt().unwrap_or_default()
            );
            let path = root.join(format!("incognito-{nonce}"));
            match std::fs::create_dir(&path) {
                Ok(()) => {
                    let owner = DisposableProfileOwner { pid, process_start };
                    let owner_json = serde_json::to_vec(&owner)?;
                    if let Err(error) = std::fs::write(path.join(DISPOSABLE_OWNER_FILE), owner_json)
                    {
                        let _ = std::fs::remove_dir_all(&path);
                        return Err(error.into());
                    }
                    return Ok(Self { path });
                }
                Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => continue,
                Err(error) => return Err(error.into()),
            }
        }
        Err("could not allocate a unique incognito user-data directory".into())
    }

    fn path(&self) -> &Path {
        &self.path
    }

    fn cleanup_abandoned(root: &Path) -> BrowserResult<()> {
        let mut candidates = Vec::new();
        for entry in std::fs::read_dir(root)? {
            let entry = entry?;
            if !entry.file_type()?.is_dir()
                || !entry
                    .file_name()
                    .to_string_lossy()
                    .starts_with("incognito-")
            {
                continue;
            }
            let bytes = match std::fs::read(entry.path().join(DISPOSABLE_OWNER_FILE)) {
                Ok(bytes) => bytes,
                Err(_) => continue,
            };
            let owner = match serde_json::from_slice::<DisposableProfileOwner>(&bytes) {
                Ok(owner) if owner.pid != 0 && owner.process_start != 0 => owner,
                _ => continue,
            };
            candidates.push((entry.path(), owner));
            if candidates.len() == DISPOSABLE_CLEANUP_BATCH {
                reap_disposable_candidates(&mut candidates)?;
            }
        }
        reap_disposable_candidates(&mut candidates)
    }
}

fn reap_disposable_candidates(
    candidates: &mut Vec<(PathBuf, DisposableProfileOwner)>,
) -> BrowserResult<()> {
    if candidates.is_empty() {
        return Ok(());
    }
    let pids = candidates
        .iter()
        .map(|(_, owner)| Pid::from_u32(owner.pid))
        .collect::<Vec<_>>();
    let mut system = System::new();
    system.refresh_processes(ProcessesToUpdate::Some(&pids), true);
    for (path, owner) in candidates.drain(..) {
        let live_start = system
            .process(Pid::from_u32(owner.pid))
            .map(|process| process.start_time());
        if live_start != Some(owner.process_start)
            && let Err(error) = std::fs::remove_dir_all(path)
            && error.kind() != std::io::ErrorKind::NotFound
        {
            return Err(error.into());
        }
    }
    Ok(())
}

fn process_start_identity(pid: u32) -> Option<u64> {
    let pid = Pid::from_u32(pid);
    let mut system = System::new();
    system.refresh_processes(ProcessesToUpdate::Some(&[pid]), true);
    system.process(pid).map(|process| process.start_time())
}

impl Drop for DisposableProfileDir {
    fn drop(&mut self) {
        if let Err(error) = std::fs::remove_dir_all(&self.path)
            && error.kind() != std::io::ErrorKind::NotFound
        {
            tracing::warn!(path = %self.path.display(), %error, "could not remove disposable incognito profile");
        }
    }
}

impl CdpBrowserSession {
    /// Drain the number of CDP events dropped by this session's policy
    /// interception worker. Lag remains diagnostic state and never replaces a
    /// concrete navigation denial.
    pub fn take_policy_event_lagged_count(&self) -> u64 {
        self.policy_interception
            .as_ref()
            .map_or(0, PolicyInterception::take_lagged_events)
    }

    pub(crate) async fn enable_file_chooser_interception(&self) -> BrowserResult<()> {
        // Interception is scoped to each CDP target session. Repeating this
        // idempotent command when an action needs it also arms a previously
        // attached target that was selected before uploads were first used.
        self.cdp.set_file_chooser_interception(true).await?;
        self.file_chooser_interception
            .store(true, Ordering::Relaxed);
        Ok(())
    }

    /// PID of Chrome launched by this session, absent for attached sessions.
    pub fn owned_chrome_pid(&self) -> Option<u32> {
        self.chrome.as_ref().map(|chrome| chrome.pid)
    }

    /// Loopback CDP port this session is using. For an owned browser launched
    /// with port 0 this is the port Chromium bound, not the requested value.
    pub fn endpoint_port(&self) -> u16 {
        self.endpoint_port
    }

    /// Verified browser WebSocket URL for Chrome launched by this session.
    pub fn owned_browser_ws_url(&self) -> Option<&str> {
        self.chrome.as_ref().map(|chrome| chrome.browser_ws_url())
    }

    /// Number of CDP commands issued by this session's page connection.
    pub fn cdp_request_count(&self) -> u64 {
        self.cdp.request_count()
    }

    /// Total time spent awaiting responses from the page's CDP connection.
    pub fn cdp_wait_nanos(&self) -> u64 {
        self.cdp.cdp_wait_nanos()
    }

    /// Read-only startup phase timings captured while creating this session.
    pub fn startup_diagnostics(&self) -> &StartupDiagnostics {
        &self.startup_diagnostics
    }

    /// Return the lifecycle milestones reached by this session.
    pub fn lifecycle_diagnostics(&self) -> LifecycleDiagnostics {
        LifecycleDiagnostics::from_bits(self.lifecycle_phases.load(Ordering::Acquire))
    }

    pub(crate) fn mark_lifecycle_phase(&self, phase: LifecyclePhase) {
        self.lifecycle_phases
            .fetch_or(phase.bit(), Ordering::Release);
    }

    /// Current reconnect lifecycle state for this session.
    pub fn reconnect_state(&self) -> ReconnectState {
        let state = self
            .reconnect_state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        *state
    }

    fn mark_reconnect_state(&self, state: ReconnectState) {
        let mut guard = self
            .reconnect_state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        *guard = state;
    }

    /// Transition into in-place recovery after a dropped CDP connection.
    pub fn begin_reconnect(&self) {
        self.mark_reconnect_state(self.reconnect_state().begin_recovery());
    }

    /// Record that in-place recovery re-attached to the same browser target.
    pub fn mark_reconnected(&self) {
        self.mark_reconnect_state(self.reconnect_state().recovered());
    }

    /// Record that in-place recovery failed or was not safe to retry.
    pub fn mark_reconnect_failed(&self) {
        self.mark_reconnect_state(self.reconnect_state().failed());
    }

    /// Recover a dropped CDP session by re-attaching to the same browser target.
    ///
    /// Recovery reuses the existing browser endpoint and re-attaches to the
    /// last recorded target instead of launching a second browser. The session
    /// must not already be in a terminal recovery state.
    pub async fn recover_dropped_session(&mut self) -> BrowserResult<()> {
        if self.reconnect_state().is_terminal() {
            return Err("recovery is not permitted in a terminal state".into());
        }
        self.begin_reconnect();
        let Some(browser_ws_url) = self.browser_ws_url.as_ref() else {
            self.mark_reconnect_failed();
            return Err("cannot recover: no browser endpoint is pinned".into());
        };
        let cdp = CdpClient::connect(browser_ws_url).await?;
        self.cdp = cdp;
        let Some(target_id) = self.topology.lock().await.active_target_id.clone() else {
            self.mark_reconnect_failed();
            return Err("cannot recover: no active browser target is recorded".into());
        };
        if let Err(error) = self.select_target(&target_id).await {
            self.mark_reconnect_failed();
            return Err(error);
        }
        self.mark_reconnected();
        Ok(())
    }

    /// Allocate a bounded, session-local identifier for one action attempt.
    ///
    /// The identifier is intentionally opaque to callers. It is unique within
    /// a session and gives later trace and recovery phases one stable join key.
    pub(crate) fn next_execution_id(&self) -> String {
        format!(
            "act_{}",
            self.execution_sequence.fetch_add(1, Ordering::Relaxed)
        )
    }

    /// Measure CDP response wait time initiated by one async operation.
    pub async fn measure_cdp_wait<F>(&self, future: F) -> (F::Output, u64)
    where
        F: std::future::Future,
    {
        self.cdp.measure_cdp_wait(future).await
    }

    /// Start a session using the policy embedded in `options`, without viewport emulation.
    pub async fn start(options: &SessionOptions) -> BrowserResult<Self> {
        let policy = match &options.policy {
            Some(policy) => policy.clone(),
            None => BrowserPolicy::development(std::env::current_dir()?)?,
        };
        Self::start_with_policy_and_viewport(options, policy, None).await
    }

    /// Start a session using the policy embedded in `options` and CSS viewport dimensions.
    pub async fn start_with_viewport(
        options: &SessionOptions,
        viewport: Option<(i64, i64)>,
    ) -> BrowserResult<Self> {
        let policy = match &options.policy {
            Some(policy) => policy.clone(),
            None => BrowserPolicy::development(std::env::current_dir()?)?,
        };
        Self::start_with_policy_and_viewport(options, policy, viewport).await
    }

    /// Start a session with an explicit browser policy and no viewport emulation.
    pub async fn start_with_policy(
        options: &SessionOptions,
        policy: BrowserPolicy,
    ) -> BrowserResult<Self> {
        Self::start_with_policy_and_viewport(options, policy, None).await
    }

    /// Start an attached session only if its browser WebSocket URL matches
    /// `expected_browser_ws_url`.
    ///
    /// The expected URL is pinned through CDP connection setup, so a replaced
    /// endpoint is rejected rather than adopted after a time-of-check race.
    pub async fn start_attached_to_browser_ws_url(
        options: &SessionOptions,
        expected_browser_ws_url: &str,
    ) -> BrowserResult<Self> {
        if !options.attach {
            return Err("expected browser endpoint pin requires attach mode".into());
        }
        let policy = match &options.policy {
            Some(policy) => policy.clone(),
            None => BrowserPolicy::development(std::env::current_dir()?)?,
        };
        Self::start_with_policy_and_viewport_checked(
            options,
            policy,
            None,
            Some(expected_browser_ws_url),
        )
        .await
    }

    /// Start a session with an explicit browser policy and optional CSS viewport dimensions.
    pub async fn start_with_policy_and_viewport(
        options: &SessionOptions,
        policy: BrowserPolicy,
        viewport: Option<(i64, i64)>,
    ) -> BrowserResult<Self> {
        Self::start_with_policy_and_viewport_checked(options, policy, viewport, None).await
    }

    async fn start_with_policy_and_viewport_checked(
        options: &SessionOptions,
        mut policy: BrowserPolicy,
        viewport: Option<(i64, i64)>,
        expected_browser_ws_url: Option<&str>,
    ) -> BrowserResult<Self> {
        let startup_started = Instant::now();
        if let Some((width, height)) = viewport {
            validate_viewport_dimensions(width, height)?;
        }
        options.validate()?;
        if options.attach {
            policy.require(PolicyCapability::Attach)?;
        }
        if !options.attach && !options.incognito {
            policy.require(PolicyCapability::PersistentProfile)?;
        }
        let resolver_rules = policy.prepare_hardened_session(options.attach).await?;
        let chrome_path =
            if options.attach {
                None
            } else {
                Some(resolve_chrome_path(options.chrome_path.clone()).ok_or(
                    "Chrome/Chromium not found; run install-chromium or pass --chrome-path",
                )?)
            };
        let profile_manager = ProfileManager::for_browser(chrome_path.as_deref());
        let mut profile_lock = None;
        let mut disposable_profile = None;
        let mut chrome = None;
        let launch_endpoint_started = Instant::now();

        // Hold an OS-backed lock until the launched child has been verified
        // and its CDP connection is established. A second Glass process that
        // starts at the same time will re-check the port after this session
        // owns it instead of accepting our endpoint as its own.
        // Port 0 means Chrome itself picks a free port at bind time and the
        // launcher reads it back off the child's stderr: there is nothing to
        // reserve, lock, or pre-check, and no window in which another
        // process could claim the port.
        let _launch_lock = if options.attach || options.port == 0 {
            None
        } else {
            Some(PortLaunchLock::acquire(options.port).await?)
        };

        if options.attach {
            if !check_chrome_health(options.port).await {
                return Err(format!(
                    "cannot attach: no healthy Chrome CDP endpoint is listening on port {}; start Chrome with remote debugging or choose another --port",
                    options.port
                )
                .into());
            }
        } else {
            if options.port != 0 && is_port_occupied(options.port).await {
                return Err(format!(
                    "CDP port {} is already occupied; use --attach to connect to that Chrome endpoint or choose another --port",
                    options.port
                )
                .into());
            }

            let profile_dir = if options.incognito {
                let directory = DisposableProfileDir::create()?;
                let path = directory.path().to_path_buf();
                disposable_profile = Some(directory);
                path
            } else {
                profile_lock =
                    Some(profile_manager.lock_profile(&options.profile, &options.profile)?);
                profile_manager.ensure_profile_dir(&options.profile)?
            };
            chrome = Some(
                launch_chrome_with_viewport(
                    chrome_path
                        .as_deref()
                        .expect("owned launch resolved Chrome before profile setup"),
                    options.port,
                    Some(&profile_dir),
                    options.headed,
                    options.incognito,
                    resolver_rules.as_deref(),
                    viewport,
                )
                .await?,
            );
        }
        let launch_endpoint_ms = startup_elapsed_ms(launch_endpoint_started);
        // The port the endpoint is actually served on: the requested one,
        // or the port Chrome itself chose when launched with port 0.
        let endpoint_port = chrome
            .as_ref()
            .map(|process| process.port)
            .unwrap_or(options.port);
        let page_target_result = async {
            let started = Instant::now();
            let result = if options.attach {
                get_ws_url(options.port, options.target_id.as_deref()).await
            } else {
                wait_for_ws_url(endpoint_port, options.target_id.as_deref()).await
            };
            (result, startup_elapsed_ms(started))
        };
        let browser_ws_result = async {
            let started = Instant::now();
            let result = if options.attach {
                get_browser_ws_url(options.port).await
            } else {
                chrome
                    .as_ref()
                    .map(|process| process.browser_ws_url().to_string())
                    .ok_or_else(|| "owned Chrome process missing verified browser endpoint".into())
            };
            let result = result.and_then(|url| match expected_browser_ws_url {
                Some(expected) if url != expected => Err(format!(
                    "attached browser endpoint changed; expected {expected}, received {url}"
                )
                .into()),
                _ => Ok(url),
            });
            (result, startup_elapsed_ms(started))
        };
        let (ws_result, browser_ws_result) = tokio::join!(page_target_result, browser_ws_result);
        let (ws_result, page_target_wait_ms) = ws_result;
        let (browser_ws_result, browser_endpoint_wait_ms) = browser_ws_result;
        let ws_url = match ws_result {
            Ok(url) => url,
            Err(error) => {
                if let Some(process) = chrome.as_mut() {
                    let _ = process.shutdown().await;
                }
                return Err(error);
            }
        };
        let target_id = ws_url
            .rsplit('/')
            .next()
            .filter(|id| !id.is_empty())
            .ok_or("page WebSocket URL contained no target ID")?
            .to_string();
        let cdp_connect_started = Instant::now();
        let browser_ws_url = match browser_ws_result {
            Ok(url) => url,
            Err(error) => {
                if let Some(process) = chrome.as_mut() {
                    let _ = process.shutdown().await;
                }
                return Err(error);
            }
        };
        let cdp = match CdpClient::connect(&browser_ws_url).await {
            Ok(cdp) => cdp,
            Err(error) => {
                if let Some(process) = chrome.as_mut() {
                    let _ = process.shutdown().await;
                }
                return Err(error);
            }
        };
        let cdp_connect_ms = browser_endpoint_wait_ms + startup_elapsed_ms(cdp_connect_started);
        let target_attach_started = Instant::now();
        let launched_incognito_context_id = if !options.attach && options.incognito {
            match target_browser_context_id(&cdp, &target_id, true).await {
                Ok(context_id) => context_id,
                Err(error) => {
                    cdp.close().await;
                    if let Some(process) = chrome.as_mut() {
                        let _ = process.shutdown().await;
                    }
                    return Err(error.into());
                }
            }
        } else {
            None
        };

        cdp.send_browser(
            "Target.setDiscoverTargets",
            Some(serde_json::json!({"discover": true})),
        )
        .await?;
        let attached = cdp
            .send_browser(
                "Target.attachToTarget",
                Some(serde_json::json!({"targetId": target_id, "flatten": true})),
            )
            .await?;
        let session_id = attached["sessionId"]
            .as_str()
            .ok_or("Target.attachToTarget returned no sessionId")?
            .to_string();
        cdp.set_active_target_route(
            Some(target_id.clone()),
            Some(session_id.clone()),
            None,
            None,
        );
        let target_attach_ms = startup_elapsed_ms(target_attach_started);
        let event_setup_started = Instant::now();

        let setup = cdp.enable_observation_events().await;
        if let Err(error) = setup {
            cdp.close().await;
            if let Some(process) = chrome.as_mut() {
                let _ = process.shutdown().await;
            }
            return Err(Box::new(error));
        }
        let event_setup_ms = startup_elapsed_ms(event_setup_started);
        let scoped_target_ids = if policy.isolate_attached_target() {
            HashSet::from([target_id.clone()])
        } else {
            HashSet::default()
        };
        let topology = Arc::new(Mutex::new(TopologyRegistry {
            active_target_id: Some(target_id.clone()),
            active_target_session_id: Some(session_id.clone()),
            active_session_id: Some(session_id.clone()),
            scoped_root_target_id: policy
                .isolate_attached_target()
                .then_some(target_id.clone()),
            scoped_target_ids,
            ..TopologyRegistry::default()
        }));
        let policy_arm_started = Instant::now();
        // Isolated attached lanes are owned by the shared target-control
        // plane, which is already intercepting their exact host policy before
        // release. A second lane-side Fetch interceptor can supersede that
        // owner session in Chromium and weaken enforcement when the lane
        // exits, so owner-mediated lanes deliberately do not arm their own.
        let policy_interception = if policy.requires_network_interception()
            && !policy.target_control_only()
            && !policy.isolate_attached_target()
        {
            Some(
                PolicyInterception::start(
                    cdp.clone(),
                    policy.clone(),
                    session_id.clone(),
                    Arc::clone(&topology),
                )
                .await?,
            )
        } else {
            None
        };
        let policy_arm_ms = startup_elapsed_ms(policy_arm_started);

        let page_revision = Arc::new(AtomicU64::new(1));
        let observation_context = Arc::new(Mutex::new(None));
        let mut events = cdp.subscribe_events();
        let revision_for_events = Arc::clone(&page_revision);
        let observation_context_for_events = Arc::clone(&observation_context);
        tokio::spawn(async move {
            while let Ok(event) = events.recv().await {
                if context_event_invalidates_observation(&event.method) {
                    revision_for_events.fetch_add(1, Ordering::Relaxed);
                }
                if observation_context_invalidates(&event.method) {
                    observation_context_for_events.lock().await.take();
                }
            }
        });

        let file_choosers = Arc::new(Mutex::new(HashMap::new()));
        let mut topology_events = cdp.subscribe_events_with_params();
        let topology_for_events = Arc::clone(&topology);
        let file_choosers_for_events = Arc::clone(&file_choosers);
        let initial_session_for_events = session_id.clone();
        let cdp_for_events = cdp.clone();
        // Chrome pauses auto-attached targets (for example a window.open
        // popup) until they are resumed, even without waitForDebuggerOnStart,
        // and the opener's click never completes meanwhile. Ordinary sessions
        // resume them here; hardened and shared-owner sessions resume only
        // after network interception is armed.
        let resume_attached_targets =
            !policy.requires_network_interception() && !policy.target_control_only();
        tokio::spawn(async move {
            loop {
                match topology_events.recv().await {
                    Ok(event) => {
                        if event.method == "Target.targetCreated"
                            && event.params["targetInfo"]["type"] == "page"
                        {
                            cdp_for_events.mark_foreground_stale();
                        }
                        if event.method == "Target.attachedToTarget"
                            && let Some(attached) = event.params["sessionId"].as_str()
                        {
                            let info = &event.params["targetInfo"];
                            let page = info["type"].as_str() == Some("page");
                            let in_scope = if page {
                                let target_id = info["targetId"].as_str().unwrap_or_default();
                                let opener_id = info["openerId"].as_str();
                                let mut topology = topology_for_events.lock().await;
                                scoped_target_allowed(&mut topology, target_id, opener_id)
                            } else {
                                true
                            };
                            if !in_scope {
                                let cdp = cdp_for_events.clone();
                                let attached = attached.to_owned();
                                tokio::spawn(async move {
                                    let _ = cdp
                                        .send_browser(
                                            "Target.detachFromTarget",
                                            Some(serde_json::json!({"sessionId": attached})),
                                        )
                                        .await;
                                });
                            } else if resume_attached_targets {
                                let cdp = cdp_for_events.clone();
                                let attached = attached.to_owned();
                                tokio::spawn(async move {
                                    if page {
                                        let _ = emulate_focus(&cdp, &attached).await;
                                    }
                                    let _ = cdp
                                        .send_to_session(
                                            &attached,
                                            "Runtime.runIfWaitingForDebugger",
                                            None,
                                        )
                                        .await;
                                });
                            }
                        }
                        if event.method == "Page.fileChooserOpened" {
                            let session_key = event
                                .session_id
                                .clone()
                                .unwrap_or_else(|| initial_session_for_events.clone());
                            file_choosers_for_events.lock().await.insert(
                                session_key,
                                OpenFileChooser {
                                    backend_node_id: event.params["backendNodeId"].as_i64(),
                                    multiple: event.params["mode"].as_str()
                                        == Some("selectMultiple"),
                                },
                            );
                        } else if (event.method == "Page.frameNavigated"
                            && event.params["frame"]["parentId"].is_null())
                            || event.method == "Inspector.targetCrashed"
                        {
                            let session_key = event
                                .session_id
                                .clone()
                                .unwrap_or_else(|| initial_session_for_events.clone());
                            file_choosers_for_events.lock().await.remove(&session_key);
                        } else if event.method == "Target.detachedFromTarget"
                            && let Some(session_key) = event.params["sessionId"].as_str()
                        {
                            file_choosers_for_events.lock().await.remove(session_key);
                        }
                        let mut topology = topology_for_events.lock().await;
                        let selected_frame = topology.active_frame_id.clone();
                        let selected_session = topology.active_session_id.clone();
                        let selected_context_invalidated = event.method == "Page.frameNavigated"
                            && event.params["frame"]["id"].as_str() == selected_frame.as_deref();
                        if apply_topology_event(&mut topology, &event) {
                            cdp_for_events.set_active_target_route(None, None, None, None);
                        } else if selected_frame.is_some() && topology.active_frame_id.is_none() {
                            cdp_for_events.set_active_route(
                                topology.active_session_id.clone(),
                                None,
                                None,
                            );
                        } else if selected_session != topology.active_session_id
                            || selected_context_invalidated
                        {
                            cdp_for_events.set_active_route(
                                topology.active_session_id.clone(),
                                topology.active_frame_id.clone(),
                                None,
                            );
                        }
                    }
                    Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => {
                        topology_for_events.lock().await.event_loss_count += 1;
                        let _ = resync_topology(&cdp_for_events, &topology_for_events).await;
                    }
                    Err(tokio::sync::broadcast::error::RecvError::Closed) => break,
                }
            }
        });
        let control_plane = if policy.target_control_only() {
            let control_plane = BrowserControlPlane::start(cdp.clone());
            cdp.send_browser(
                "Target.setAutoAttach",
                Some(serde_json::json!({
                    "autoAttach": true,
                    "waitForDebuggerOnStart": true,
                    "flatten": true,
                    "filter": [{"type": "page"}]
                })),
            )
            .await?;
            Some(control_plane)
        } else {
            let _ = emulate_focus(&cdp, &session_id).await;
            if !policy.isolate_attached_target() {
                cdp.send_browser(
                    "Target.setAutoAttach",
                    Some(serde_json::json!({
                        "autoAttach": true,
                        "waitForDebuggerOnStart": policy.requires_network_interception(),
                        "flatten": true
                    })),
                )
                .await?;
            }
            None
        };
        let startup_diagnostics = StartupDiagnostics {
            launch_endpoint_ms,
            page_target_wait_ms,
            cdp_connect_ms,
            target_attach_ms,
            event_setup_ms,
            policy_arm_ms,
            total_startup_ms: 0,
        };

        let mut session = Self {
            cdp,
            chrome,
            endpoint_port,
            disposable_profile,
            launched_incognito_context_id,
            profile: options.profile.clone(),
            _profile_lock: profile_lock,
            interaction_mode: options.interaction_mode,
            user_agent_original: Mutex::new(None),
            polite_last_request: Mutex::new(None),
            mouse: MouseEngine::new(),
            pointer: Mutex::new(None),
            page_revision,
            execution_sequence: AtomicU64::new(1),
            observation_cache: Mutex::new(None),
            accessibility_cache: Mutex::new(None),
            observation_context,
            network_wait_leases: Arc::new(Mutex::new(NetworkLeaseState::default())),
            diagnostic_leases: Arc::new(Mutex::new(DiagnosticLeaseState::default())),
            download_scope: Arc::new(Mutex::new(())),
            download_sequence: AtomicU64::new(0),
            topology,
            popup_click_scope: Mutex::new(()),
            file_chooser_interception: AtomicBool::new(false),
            file_choosers,
            upload_root: std::fs::canonicalize(std::env::current_dir()?)?,
            policy: policy.clone(),
            policy_interception,
            control_plane,
            audit_log: std::sync::Mutex::new(VecDeque::new()),
            audit_sequence: AtomicU64::new(1),
            startup_diagnostics,
            lifecycle_phases: AtomicU8::new(0),
            browser_ws_url: Some(browser_ws_url.clone()),
            reconnect_state: std::sync::Mutex::new(ReconnectState::Idle),
            audit_enabled: options.audit,
        };
        let initialize_frame = async {
            let frame_id = match options.frame_id.as_deref() {
                Some(frame_id) => frame_id.to_string(),
                None => {
                    session
                        .list_frames()
                        .await?
                        .into_iter()
                        .next()
                        .ok_or("active target returned no main frame")?
                        .id
                }
            };
            session.select_frame(&frame_id).await?;
            session.synchronize_persistent_revision().await?;
            if let Some((width, height)) = viewport {
                session.set_viewport(width, height, None, None).await?;
            }
            Ok::<(), Box<dyn Error>>(())
        }
        .await;
        if let Err(error) = initialize_frame {
            let _ = session.close().await;
            return Err(error);
        }
        session.startup_diagnostics.total_startup_ms = startup_elapsed_ms(startup_started);
        session.mark_lifecycle_phase(LifecyclePhase::BrowserReady);
        Ok(session)
    }

    /// Explicit privileged escape hatch for benchmark and protocol diagnostics.
    /// Hardened sessions deny it unless `raw-cdp` is deliberately allowed.
    pub fn raw_cdp(&self) -> BrowserResult<&CdpClient> {
        self.policy.require(PolicyCapability::RawCdp)?;
        Ok(&self.cdp)
    }

    pub fn profile_name(&self) -> &str {
        &self.profile
    }

    pub fn policy(&self) -> &BrowserPolicy {
        &self.policy
    }

    /// Whether the Chrome process was explicitly attached rather than launched
    /// by this session.
    pub fn is_attached(&self) -> bool {
        self.chrome.is_none()
    }

    /// Whether this session owns the Chrome process and will stop it on close.
    pub fn owns_chrome(&self) -> bool {
        self.chrome.is_some()
    }

    /// Override the viewport metrics for device emulation.
    ///
    /// Uses CDP `Emulation.setDeviceMetricsOverride`. Reset on session close
    /// or call with `width: 0, height: 0` to clear.
    pub async fn set_viewport(
        &self,
        width: i64,
        height: i64,
        device_scale_factor: Option<f64>,
        is_mobile: Option<bool>,
    ) -> BrowserResult<()> {
        if width == 0 && height == 0 {
            self.cdp.clear_device_metrics_override().await?;
        } else {
            validate_viewport_dimensions(width, height)?;
            self.cdp
                .set_device_metrics_override(
                    width,
                    height,
                    device_scale_factor.unwrap_or(1.0),
                    is_mobile.unwrap_or(false),
                )
                .await?;
        }
        Ok(())
    }

    /// Build a bounded failure-trace pack suitable for agent self-correction.
    ///
    /// The returned bundle includes the last compact observation, an action outcome,
    /// an error message, and the active topology state. It is deliberately bounded
    /// (≤ 8 KiB), redacted for secrets, and excludes DOM/expression/screenshot
    /// payloads. Agents can use this to decide whether to re-observe, select a
    /// different target, or escalate without a full DOM round-trip.
    pub async fn failure_trace(
        &self,
        mut outcome: ActionOutcome,
        error: impl Into<String>,
    ) -> FailureTracePack {
        const MAX_TRACE_BYTES: usize = 8192;
        const MAX_ERROR_BYTES: usize = 512;

        let mut error_text = redact_diagnostic_text(&error.into());
        if error_text.len() > MAX_ERROR_BYTES {
            let mut end = MAX_ERROR_BYTES;
            while end > 0 && !error_text.is_char_boundary(end) {
                end -= 1;
            }
            error_text.truncate(end);
        }

        // Failure traces are diagnostics, never a continuation of the
        // value-bearing action result. Remove arbitrary evidence and scrub
        // labels before serializing the trace.
        if let Some(target) = outcome.target.as_mut() {
            target.label = redact_diagnostic_text(&target.label);
        }
        outcome.evidence = None;

        let last_observation = self.observation_cache.lock().await.as_ref().map(|cached| {
            let mut page = cached.context.page.clone();
            page.url = redact_diagnostic_url(&page.url);
            page.title = redact_diagnostic_text(&page.title);
            let mut interactive = cached.context.accessibility.interactive.clone();
            for control in &mut interactive {
                control.name = redact_diagnostic_text(&control.name);
                control.value = None;
                control.selected_option = None;
            }
            CompactObservationTrace {
                page,
                revision: cached.revision,
                interactive,
                completeness: cached.context.accessibility.completeness.clone(),
            }
        });

        let topology = topology::trace_for(&self.topology).await;

        let pack = FailureTracePack {
            outcome,
            error: error_text,
            last_observation,
            topology,
            trace_bytes: 0,
        };

        // Measure and cap at MAX_TRACE_BYTES by dropping observation if needed
        let serialized = serde_json::to_string(&pack).unwrap_or_default();
        if serialized.len() <= MAX_TRACE_BYTES {
            FailureTracePack {
                trace_bytes: serialized.len(),
                ..pack
            }
        } else {
            // Drop the observation to fit within budget
            FailureTracePack {
                last_observation: None,
                trace_bytes: 0,
                ..pack
            }
        }
    }

    /// Build a failure trace for an operation that did not produce an
    /// [`ActionOutcome`], such as navigation, waiting, or invalid input.
    pub async fn failure_trace_for(
        &self,
        action: ActionKind,
        error: impl Into<String>,
    ) -> FailureTracePack {
        let (target_id, frame_id) = {
            let topology = self.topology.lock().await;
            (
                topology.active_target_id.clone().unwrap_or_default(),
                topology.active_frame_id.clone().unwrap_or_default(),
            )
        };
        self.failure_trace(
            ActionOutcome {
                status: ActionStatus::Succeeded,
                action,
                execution_id: self.next_execution_id(),
                target: None,
                revision: self.page_revision.load(Ordering::Relaxed),
                previous_revision: self.page_revision.load(Ordering::Relaxed),
                current_revision: self.page_revision.load(Ordering::Relaxed),
                target_id,
                frame_id,
                verification: ActionVerificationEvidence::default(),
                evidence: None,
            },
            error,
        )
        .await
    }

    /// Return a snapshot of the current session audit log.
    ///
    /// The log records high-risk operations (navigate, evaluate, upload,
    /// download, attach) with bounded, redacted detail. It is only populated
    /// when `--audit` is set on session start. Entries are bounded to
    /// [`MAX_AUDIT_ENTRIES`]; the oldest are dropped on overflow.
    pub fn audit_log(&self) -> Vec<AuditEntry> {
        self.audit_log
            .lock()
            .map(|log| log.iter().cloned().collect())
            .unwrap_or_default()
    }

    pub(crate) fn record_audit(&self, operation: &str, detail: impl Into<String>) {
        if !self.audit_enabled {
            return;
        }
        let sequence = self.audit_sequence.fetch_add(1, Ordering::Relaxed);
        let detail_text = detail.into();
        const MAX_AUDIT_DETAIL_BYTES: usize = 256;
        let detail_text = truncate_utf8_bytes(&detail_text, MAX_AUDIT_DETAIL_BYTES);
        let preset = format!("{:?}", self.policy.preset());
        if let Ok(mut log) = self.audit_log.lock() {
            log.push_back(AuditEntry {
                sequence,
                operation: operation.to_string(),
                detail: detail_text,
                policy_preset: preset,
            });
            while log.len() > MAX_AUDIT_ENTRIES {
                log.pop_front();
            }
        }
    }

    pub async fn close(mut self) -> BrowserResult<()> {
        // Emulation overrides are session-scoped even when attaching to a
        // caller-owned browser. Clear them before detaching so the next
        // consumer never inherits Glass's test conditions.
        let _ = self.set_user_agent(None, None, None).await;
        let _ = self
            .cdp
            .send(
                "Network.emulateNetworkConditions",
                Some(serde_json::json!({
                    "offline": false,
                    "latency": 0,
                    "downloadThroughput": -1,
                    "uploadThroughput": -1,
                    "connectionType": "none"
                })),
            )
            .await;
        let _ = self
            .cdp
            .send(
                "Emulation.setCPUThrottlingRate",
                Some(serde_json::json!({"rate": 1.0})),
            )
            .await;
        let _ = self.cdp.clear_device_metrics_override().await;
        if self.chrome.is_some() {
            // `Browser.close` lets Chrome commit profile-backed storage before
            // the owned child process falls back to termination below. A page
            // target can close its websocket before replying, so this is best
            // effort and intentionally bounded.
            let _ =
                tokio::time::timeout(OWNED_BROWSER_CLOSE_TIMEOUT, self.cdp.close_browser()).await;
        }
        if let Some(interception) = self.policy_interception.take() {
            interception.shutdown().await;
        }
        if let Some(control_plane) = self.control_plane.take() {
            control_plane.shutdown().await;
        }
        self.cdp.close().await;
        let shutdown_result = if let Some(process) = self.chrome.as_mut() {
            process.shutdown().await
        } else {
            Ok(())
        };
        self.chrome = None;
        // Drop after the owned child has stopped so Chrome no longer holds
        // files in the disposable user-data directory.
        drop(self.disposable_profile.take());
        shutdown_result
    }
}

fn validate_viewport_dimensions(width: i64, height: i64) -> BrowserResult<()> {
    if !(320..=10000).contains(&width) || !(240..=10000).contains(&height) {
        return Err("viewport dimensions must be width 320..10000 and height 240..10000".into());
    }
    Ok(())
}

#[cfg(test)]
mod tests;

/// Keep a page rendering as if focused. Without this, a page loses
/// requestAnimationFrame as soon as it opens a popup, and actions on it stall.
async fn emulate_focus(
    cdp: &CdpClient,
    session_id: &str,
) -> Result<serde_json::Value, crate::browser::cdp::CdpError> {
    cdp.send_to_session(
        session_id,
        "Emulation.setFocusEmulationEnabled",
        Some(serde_json::json!({"enabled": true})),
    )
    .await
}
