//! Semantic backend adapter for the Glass-owned native engine.
//!
//! The adapter is intentionally small: the native engine owns DOM and
//! lifecycle state, while this module translates only the stable
//! `browser_backend` contract.
//!
//! Some backend operations still hold the target registry across
//! content-worker awaits to keep frame topology transactional. The async effect
//! pump and parent-frame/script owner routes snapshot state before waiting.
//! Removing the remaining waits requires reconciling a topology snapshot and
//! validating target/frame identities before commit; simply dropping the guard
//! could expose or restore a half-reconciled frame tree.
#![allow(clippy::await_holding_lock)]

use super::native_engine::{
    MAX_NATIVE_EFFECTS, MAX_NATIVE_EVENTSOURCE_CONNECTIONS, MAX_NATIVE_EVENTSOURCE_RECONNECTS,
    MAX_NATIVE_VIEWPORT_DIMENSION, MAX_NATIVE_WEBSOCKET_CLOSE_REASON_BYTES,
    MAX_NATIVE_WEBSOCKET_EVENTS, MAX_NATIVE_WEBSOCKET_MESSAGE_BYTES, MAX_NATIVE_WORKER_MESSAGES,
    NATIVE_EVENTSOURCE_INITIAL_RETRY, NATIVE_EVENTSOURCE_MAX_RETRY,
    NATIVE_WEBSOCKET_CONNECT_TIMEOUT, NativeAction, NativeAsyncEffectTurn,
    NativeContentAsyncEffectNotification, NativeCookieChange, NativeCspViolation,
    NativeDialogControlPlane, NativeDialogController, NativeEffect, NativeEngine,
    NativeEngineConfig, NativeEngineError, NativeEventKind, NativeEventSourceParser, NativeFile,
    NativeFrameScriptBinding, NativeFrameScriptContext, NativeFrameScriptRequest,
    NativeFrameScriptWindow, NativeHistoryDirection, NativeInspectionSnapshot,
    NativeLayoutSnapshot, NativeNavigationCancellation, NativeNavigationMethod,
    NativeNavigationRequest, NativeNodeSubtreeTransfer, NativeOrigin, NativePageMessagePortCommand,
    NativePageMetadata, NativePendingDialog, NativePoint, NativePopupRequest,
    NativePostMessageRequest, NativePreflightAction, NativeRequestBody, NativeScriptCommand,
    NativeServiceWorkerClientMessage, NativeServiceWorkerOpenWindowRequest,
    NativeSharedWorkerCreateRequest, NativeSharedWorkerStorageKey, NativeSurface,
    NativeTargetPreflight, NativeWebSocketEvent, NativeWindowCloseRequest,
    NativeWindowNavigationRequest, NativeWindowProxyUpdate, NativeWorkerEventSourceCommand,
    NativeWorkerMessage, NativeWorkerRegistry, NativeWorkerWebSocketCommand, Viewport,
    native_websocket_request, parse_event_source_chunk, parse_point_target,
    schedule_native_csp_report_deliveries, synchronize_service_worker_client_leases,
    validate_message_port_transfers, validate_page_message_port_command,
    validate_target_navigation_payload, validate_websocket_protocols,
    websocket_event_csp_violations, websocket_event_payload,
};
use super::native_engine::{NativeCookieJar, NativeResourceLoader};
use crate::browser::session::{
    FrameInfo, GeoLocation, NavigationControlOutcome, NetworkConditions, PageTargetInfo,
    VisualCapture, VisualCaptureMetadata, VisualCaptureOptions, VisualClip, VisualFormat,
    redact_diagnostic_text, redact_diagnostic_url,
};
use crate::browser_backend::MAX_BACKEND_ID_BYTES;
use crate::browser_backend::{
    ActionResult, BROWSER_BACKEND_SCHEMA_VERSION, BackendFuture, BackendOperation, BackendProfile,
    BackendRequest, BackendResponse, BrowserBackend, BrowserBackendError, BrowserCapability,
    BrowsingContext, CapabilityDescriptor, CaptureFormat, CaptureResult, CertificationLevel,
    CertificationProfile, DownloadOperation, DownloadResult, EffectsResult, EvidenceLevel,
    EvidenceResult, NavigationResult, Portability, PromptDecision, PromptResult, ScriptResult,
    SemanticAction, StorageResult, SupportLevel,
};
use base64::Engine as _;
use futures_util::{SinkExt, StreamExt};
use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::future::Future;
use std::ops::Deref;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};
use tokio_tungstenite::{connect_async, tungstenite::Message};

/// Stable backend ID for the Glass-owned native engine.
pub const NATIVE_ENGINE_BACKEND_ID: &str = "native-engine";
const NATIVE_ENGINE_BACKEND_VERSION: &str = "0.1";
const NATIVE_ENGINE_BROWSER_FAMILY: &str = "native";

const NATIVE_MAX_TARGETS: usize = crate::browser::session::TOPOLOGY_MAX_TARGETS;
const NATIVE_MAX_FRAMES: usize = crate::browser::session::TOPOLOGY_MAX_FRAMES;
const NATIVE_MAX_CLOSED_TARGETS: usize = NATIVE_MAX_TARGETS * 4;
const NATIVE_MAX_MESSAGE_PORT_ROUTES: usize = NATIVE_MAX_TARGETS * MAX_NATIVE_EFFECTS;
const MAX_NATIVE_ASYNC_EFFECT_OWNERS: usize = NATIVE_MAX_TARGETS * (NATIVE_MAX_FRAMES + 1);
const MAX_NATIVE_SERVICE_WORKER_TOPOLOGY_CONFLICTS: usize = 3;
type NativeEngineOwner = Arc<tokio::sync::Mutex<NativeEngine>>;

/// Native visual capture is encoded by the software renderer. The option
/// shape intentionally matches the shared visual contract so the CLI and
/// runtime surfaces cannot silently discard geometry or format options.
const NATIVE_CAPTURE_MAX_AXIS: u32 = 16_384;
const NATIVE_CAPTURE_MAX_PIXELS: usize = 4 * 1024 * 1024;

#[derive(Clone)]
struct NativeParkedFrame {
    engine: NativeEngineOwner,
    parent_id: Option<String>,
    owner_node_index: Option<u32>,
    sandboxed_modals: bool,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
struct NativeFrameDiscoveryStamp {
    document_generation: u32,
    document_revision: u64,
}

#[derive(Clone)]
struct NativeRetiredFrame {
    frame_id: String,
    engine: NativeEngineOwner,
}

#[derive(Clone)]
enum NativeFrameRoute {
    ActiveSelected,
    ActiveParked,
    ParkedSelected { target_id: String },
    ParkedParked { target_id: String },
}

#[derive(Debug, Clone)]
struct NativePageMessagePortRoute {
    context_id: String,
    frame_id: String,
}

#[derive(Debug, Clone)]
struct NativeSharedWorkerPageRoute {
    context_id: String,
    frame_id: String,
    document_generation: u32,
}

enum NativeWorkerCoordinatorEffect {
    PageMessagePort(NativePageMessagePortCommand),
    PageCookieChanges {
        changes: Vec<NativeCookieChange>,
    },
    SharedWorkerMessage(NativePageMessagePortCommand),
    SharedWorkerCreate(NativeSharedWorkerCreateRequest),
    SharedWorkerError {
        route: NativeSharedWorkerPageRoute,
        message: NativeWorkerMessage,
    },
    SharedWorkerCookieChanges {
        changes: Vec<NativeCookieChange>,
    },
}

enum NativeSharedWorkerEventSourceStreamEvent {
    Chunk {
        worker_id: u32,
        source_id: u32,
        bytes: Vec<u8>,
    },
    End {
        worker_id: u32,
        source_id: u32,
    },
    Error {
        worker_id: u32,
        source_id: u32,
        message: String,
    },
    Reconnect {
        worker_id: u32,
        source_id: u32,
    },
}

enum NativeSharedWorkerWebSocketCommand {
    Send(Message),
    Close { code: u16, reason: String },
}

enum NativeSharedWorkerWebSocketStreamEvent {
    Event {
        worker_id: u32,
        socket_id: u32,
        event: NativeWebSocketEvent,
    },
}

struct NativeSharedWorkerEventSourceState {
    worker_url: String,
    href: String,
    with_credentials: bool,
    origin: String,
    parser: NativeEventSourceParser,
    reconnects: usize,
    cancel: tokio::sync::watch::Sender<bool>,
}

struct NativeSharedWorkerWebSocketState {
    command_sender: tokio::sync::mpsc::Sender<NativeSharedWorkerWebSocketCommand>,
    cancel: tokio::sync::watch::Sender<bool>,
}

struct NativeSharedWorkerCoordinator {
    registry: NativeWorkerRegistry,
    loader: NativeResourceLoader,
    page_ports: BTreeMap<String, NativeSharedWorkerPageRoute>,
    event_sources: BTreeMap<(u32, u32), NativeSharedWorkerEventSourceState>,
    web_sockets: BTreeMap<(u32, u32), NativeSharedWorkerWebSocketState>,
    event_source_stream_sender: tokio::sync::mpsc::Sender<NativeSharedWorkerEventSourceStreamEvent>,
    event_source_stream_receiver:
        tokio::sync::mpsc::Receiver<NativeSharedWorkerEventSourceStreamEvent>,
    websocket_stream_sender: tokio::sync::mpsc::Sender<NativeSharedWorkerWebSocketStreamEvent>,
    websocket_stream_receiver: tokio::sync::mpsc::Receiver<NativeSharedWorkerWebSocketStreamEvent>,
    event_notify: Arc<tokio::sync::Notify>,
    next_connection_id: u64,
}

impl NativeSharedWorkerCoordinator {
    fn new(
        mut loader: NativeResourceLoader,
        cookie_jar: NativeCookieJar,
        event_notify: Arc<tokio::sync::Notify>,
    ) -> Self {
        loader.use_shared_cookie_jar(cookie_jar);
        let (event_source_stream_sender, event_source_stream_receiver) =
            tokio::sync::mpsc::channel(MAX_NATIVE_WORKER_MESSAGES);
        let (websocket_stream_sender, websocket_stream_receiver) =
            tokio::sync::mpsc::channel(NATIVE_SHARED_WORKER_WEBSOCKET_EVENT_QUEUE);
        Self {
            registry: NativeWorkerRegistry::new_with_parent_network_authority(),
            loader,
            page_ports: BTreeMap::new(),
            event_sources: BTreeMap::new(),
            web_sockets: BTreeMap::new(),
            event_source_stream_sender,
            event_source_stream_receiver,
            websocket_stream_sender,
            websocket_stream_receiver,
            event_notify,
            next_connection_id: 1,
        }
    }

    fn remember_cookie_changes(&mut self) -> Result<Vec<NativeCookieChange>, NativeEngineError> {
        Ok(self.loader.take_cookie_changes())
    }

    fn apply_page_cookie_changes(
        &mut self,
        changes: &[NativeCookieChange],
    ) -> Result<(), NativeEngineError> {
        self.loader.apply_cookie_changes(changes)?;
        // All browser-owned engines share this jar, so this only keeps the
        // coordinator loader's change queue from replaying page changes.
        self.loader.take_cookie_changes();
        Ok(())
    }

    fn close_event_source(&mut self, worker_id: u32, source_id: u32) {
        if let Some(source) = self.event_sources.remove(&(worker_id, source_id)) {
            let _ = source.cancel.send(true);
        }
    }

    fn close_event_sources_for_worker(&mut self, worker_id: u32) {
        let source_ids = self
            .event_sources
            .keys()
            .filter_map(|(candidate, source_id)| (*candidate == worker_id).then_some(*source_id))
            .collect::<Vec<_>>();
        for source_id in source_ids {
            self.close_event_source(worker_id, source_id);
        }
    }

    fn close_websocket(&mut self, worker_id: u32, socket_id: u32) {
        if let Some(socket) = self.web_sockets.remove(&(worker_id, socket_id)) {
            let _ = socket.cancel.send(true);
        }
    }

    fn close_websockets_for_worker(&mut self, worker_id: u32) {
        let socket_ids = self
            .web_sockets
            .keys()
            .filter_map(|(candidate, socket_id)| (*candidate == worker_id).then_some(*socket_id))
            .collect::<Vec<_>>();
        for socket_id in socket_ids {
            self.close_websocket(worker_id, socket_id);
        }
    }

    fn terminate_unowned_shared_worker(&mut self, worker_id: u32) -> bool {
        let terminated = self.registry.terminate_unowned_shared_worker(worker_id);
        if terminated {
            self.close_event_sources_for_worker(worker_id);
            self.close_websockets_for_worker(worker_id);
        }
        terminated
    }
}

fn preflight_shared_worker_connection_id(
    coordinator: &NativeSharedWorkerCoordinator,
    bridge_key: &str,
) -> Result<(u32, u64), BrowserBackendError> {
    if coordinator.page_ports.contains_key(bridge_key) {
        return Err(BrowserBackendError::InvalidConfiguration {
            field: "native SharedWorker port".into(),
            reason: "MessagePort bridge was already attached to a SharedWorker".into(),
        });
    }
    let connection_id = u32::try_from(coordinator.next_connection_id).map_err(|_| {
        BrowserBackendError::SelectionFailed {
            reason: "native SharedWorker connection identity space is exhausted".into(),
        }
    })?;
    let next_connection_id = coordinator
        .next_connection_id
        .checked_add(1)
        .ok_or_else(|| BrowserBackendError::SelectionFailed {
            reason: "native SharedWorker connection identity space is exhausted".into(),
        })?;
    Ok((connection_id, next_connection_id))
}

async fn apply_native_cookie_changes_to_live_engine(
    engine: &mut NativeEngine,
    changes: &[NativeCookieChange],
    profile_written: &mut bool,
) -> Result<(), NativeEngineError> {
    if *profile_written {
        engine.apply_cookie_changes_to_runtime_async(changes).await
    } else {
        engine.apply_cookie_changes_async(changes).await?;
        *profile_written = true;
        Ok(())
    }
}

struct ActiveNativeNavigation {
    id: u64,
    starting_revision: u64,
    cancellation: NativeNavigationCancellation,
}

struct NativeNavigationControlState {
    next_id: u64,
    active: Option<ActiveNativeNavigation>,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum NativeBrowserEffectSource {
    Popup,
    Message,
    Navigation,
    Close,
    ServiceWorkerOpenWindow,
    ServiceWorkerClientMessage,
    PageMessagePort,
}

#[derive(Clone, Copy)]
struct NativeBrowserEffectReadiness {
    popup: bool,
    message: bool,
    navigation: bool,
    close: bool,
    service_worker_open_window: bool,
    service_worker_client_message: bool,
    page_message_port: bool,
}

impl NativeBrowserEffectSource {
    fn next(self) -> Self {
        match self {
            Self::Popup => Self::Message,
            Self::Message => Self::Navigation,
            Self::Navigation => Self::Close,
            Self::Close => Self::ServiceWorkerOpenWindow,
            Self::ServiceWorkerOpenWindow => Self::ServiceWorkerClientMessage,
            Self::ServiceWorkerClientMessage => Self::PageMessagePort,
            Self::PageMessagePort => Self::Popup,
        }
    }
}

fn next_ready_native_browser_effect_source(
    cursor: &mut NativeBrowserEffectSource,
    readiness: NativeBrowserEffectReadiness,
) -> Option<NativeBrowserEffectSource> {
    for _ in 0..7 {
        let candidate = *cursor;
        *cursor = candidate.next();
        let ready = match candidate {
            NativeBrowserEffectSource::Popup => readiness.popup,
            NativeBrowserEffectSource::Message => readiness.message,
            NativeBrowserEffectSource::Navigation => readiness.navigation,
            NativeBrowserEffectSource::Close => readiness.close,
            NativeBrowserEffectSource::ServiceWorkerOpenWindow => {
                readiness.service_worker_open_window
            }
            NativeBrowserEffectSource::ServiceWorkerClientMessage => {
                readiness.service_worker_client_message
            }
            NativeBrowserEffectSource::PageMessagePort => readiness.page_message_port,
        };
        if ready {
            return Some(candidate);
        }
    }
    None
}

#[derive(Clone)]
struct NativeFrameState {
    active_frame_id: String,
    active_parent_id: Option<String>,
    active_owner_node_index: Option<u32>,
    active_sandboxed_modals: bool,
    focused_frame_id: Option<String>,
    parked: BTreeMap<String, NativeParkedFrame>,
    next_frame_number: u64,
    discovered_generation: Option<u32>,
    discovered_documents: BTreeMap<String, NativeFrameDiscoveryStamp>,
    discovered_frame_sources: BTreeMap<(String, u32), String>,
    observed_frame_owner_removal_sequences: BTreeMap<(String, u32, u32), u64>,
    pending_retired: Vec<NativeRetiredFrame>,
}

type ActiveFrameSnapshot = Option<(
    String,
    Arc<tokio::sync::Mutex<NativeEngine>>,
    NativeFrameState,
)>;

impl NativeFrameState {
    fn new(target_id: &str) -> Self {
        Self {
            active_frame_id: native_main_frame_id(target_id),
            active_parent_id: None,
            active_owner_node_index: None,
            active_sandboxed_modals: false,
            focused_frame_id: None,
            parked: BTreeMap::new(),
            next_frame_number: 1,
            discovered_generation: None,
            discovered_documents: BTreeMap::new(),
            discovered_frame_sources: BTreeMap::new(),
            observed_frame_owner_removal_sequences: BTreeMap::new(),
            pending_retired: Vec::new(),
        }
    }

    fn empty() -> Self {
        Self {
            active_frame_id: String::new(),
            active_parent_id: None,
            active_owner_node_index: None,
            active_sandboxed_modals: false,
            focused_frame_id: None,
            parked: BTreeMap::new(),
            next_frame_number: 1,
            discovered_generation: None,
            discovered_documents: BTreeMap::new(),
            discovered_frame_sources: BTreeMap::new(),
            observed_frame_owner_removal_sequences: BTreeMap::new(),
            pending_retired: Vec::new(),
        }
    }

    fn frame_count(&self) -> usize {
        self.parked.len() + usize::from(!self.active_frame_id.is_empty())
    }

    fn next_frame_id(&mut self, target_id: &str) -> String {
        loop {
            let number = self.next_frame_number;
            self.next_frame_number = self.next_frame_number.saturating_add(1);
            let candidate = format!("{target_id}:frame-{number}");
            if self.active_frame_id != candidate && !self.parked.contains_key(&candidate) {
                return candidate;
            }
        }
    }

    fn descendant_ids(&self, ancestor_id: &str) -> Vec<String> {
        let mut descendants = Vec::new();
        let mut parents = vec![ancestor_id.to_owned()];
        while let Some(parent_id) = parents.pop() {
            for (frame_id, frame) in &self.parked {
                if frame.parent_id.as_deref() == Some(parent_id.as_str())
                    && !descendants.contains(frame_id)
                {
                    descendants.push(frame_id.clone());
                    parents.push(frame_id.clone());
                }
            }
        }
        descendants
    }

    fn is_descendant(&self, frame_id: &str, ancestor_id: &str) -> bool {
        if frame_id == ancestor_id {
            return false;
        }
        let mut current = frame_id.to_owned();
        for _ in 0..NATIVE_MAX_FRAMES {
            let parent = if current == self.active_frame_id {
                self.active_parent_id.clone()
            } else {
                self.parked
                    .get(&current)
                    .and_then(|frame| frame.parent_id.clone())
            };
            let Some(parent) = parent else {
                return false;
            };
            if parent == ancestor_id {
                return true;
            }
            current = parent;
        }
        false
    }
}

fn native_frame_state_matches_snapshot(
    current: &NativeFrameState,
    snapshot: &NativeFrameState,
) -> bool {
    current.active_frame_id == snapshot.active_frame_id
        && current.active_parent_id == snapshot.active_parent_id
        && current.active_owner_node_index == snapshot.active_owner_node_index
        && current.active_sandboxed_modals == snapshot.active_sandboxed_modals
        && current.focused_frame_id == snapshot.focused_frame_id
        && current.next_frame_number == snapshot.next_frame_number
        && current.discovered_generation == snapshot.discovered_generation
        && current.discovered_documents == snapshot.discovered_documents
        && current.discovered_frame_sources == snapshot.discovered_frame_sources
        && current.observed_frame_owner_removal_sequences
            == snapshot.observed_frame_owner_removal_sequences
        && current.parked.len() == snapshot.parked.len()
        && current.parked.iter().all(|(frame_id, frame)| {
            snapshot.parked.get(frame_id).is_some_and(|expected| {
                Arc::ptr_eq(&frame.engine, &expected.engine)
                    && frame.parent_id == expected.parent_id
                    && frame.owner_node_index == expected.owner_node_index
                    && frame.sandboxed_modals == expected.sandboxed_modals
            })
        })
        && current.pending_retired.len() == snapshot.pending_retired.len()
        && current
            .pending_retired
            .iter()
            .zip(&snapshot.pending_retired)
            .all(|(retired, expected)| {
                retired.frame_id == expected.frame_id
                    && Arc::ptr_eq(&retired.engine, &expected.engine)
            })
}

#[derive(Clone)]
struct NativeParkedTarget {
    engine: NativeEngineOwner,
    opener_id: Option<String>,
    frames: NativeFrameState,
    name: Option<String>,
}

#[derive(Debug, Clone)]
struct NativeClosedTarget {
    url: String,
    name: String,
}

struct NativeTargetState {
    active_target_id: Option<String>,
    active_opener_id: Option<String>,
    active_name: Option<String>,
    active_frames: NativeFrameState,
    parked: BTreeMap<String, NativeParkedTarget>,
    closed: BTreeMap<String, NativeClosedTarget>,
    window_handles: BTreeMap<(String, String), String>,
    next_target_number: u64,
}

struct NativeServiceWorkerTargetSnapshot {
    target_id: String,
    engine: NativeEngineOwner,
    original_frames: NativeFrameState,
    reconciled_frames: NativeFrameState,
    active: bool,
}

fn native_service_worker_topology_matches_snapshot(
    targets: &NativeTargetState,
    active_engine: &NativeEngineOwner,
    snapshots: &[NativeServiceWorkerTargetSnapshot],
    committed_frames: bool,
) -> bool {
    let Some(active_snapshot) = snapshots.first() else {
        return false;
    };
    if !active_snapshot.active || snapshots.iter().skip(1).any(|snapshot| snapshot.active) {
        return false;
    }
    let active_frames = if committed_frames {
        &active_snapshot.reconciled_frames
    } else {
        &active_snapshot.original_frames
    };
    targets.active_target_id.as_deref() == Some(active_snapshot.target_id.as_str())
        && Arc::ptr_eq(active_engine, &active_snapshot.engine)
        && native_frame_state_matches_snapshot(&targets.active_frames, active_frames)
        && targets.parked.len() == snapshots.len().saturating_sub(1)
        && snapshots.iter().skip(1).all(|snapshot| {
            let expected_frames = if committed_frames {
                &snapshot.reconciled_frames
            } else {
                &snapshot.original_frames
            };
            targets
                .parked
                .get(&snapshot.target_id)
                .is_some_and(|target| {
                    Arc::ptr_eq(&target.engine, &snapshot.engine)
                        && native_frame_state_matches_snapshot(&target.frames, expected_frames)
                })
        })
}

struct NativeServiceWorkerSyncOwner {
    engine: NativeEngineOwner,
    frame_type: &'static str,
    focused: bool,
    active: bool,
}

#[cfg(test)]
struct NativeServiceWorkerPublicationTestHook {
    reached: tokio::sync::Notify,
    resume: tokio::sync::Notify,
}

#[cfg(test)]
struct NativePageMessagePortDeliveryTestHook {
    route_resolved: tokio::sync::Notify,
    resume: tokio::sync::Notify,
}

#[cfg(test)]
struct NativeCookieChangesDeliveryTestHook {
    owner_lock_pending: tokio::sync::Notify,
}

fn native_frame_route_in_state(
    targets: &NativeTargetState,
    frame_id: &str,
) -> Option<NativeFrameRoute> {
    if targets.active_frames.active_frame_id == frame_id {
        return Some(NativeFrameRoute::ActiveSelected);
    }
    if targets.active_frames.parked.contains_key(frame_id) {
        return Some(NativeFrameRoute::ActiveParked);
    }
    for (target_id, target) in &targets.parked {
        if target.frames.active_frame_id == frame_id {
            return Some(NativeFrameRoute::ParkedSelected {
                target_id: target_id.clone(),
            });
        }
        if target.frames.parked.contains_key(frame_id) {
            return Some(NativeFrameRoute::ParkedParked {
                target_id: target_id.clone(),
            });
        }
    }
    None
}

fn native_frame_route_owner_id<'a>(
    targets: &'a NativeTargetState,
    route: &'a NativeFrameRoute,
) -> Option<&'a str> {
    match route {
        NativeFrameRoute::ActiveSelected | NativeFrameRoute::ActiveParked => {
            targets.active_target_id.as_deref()
        }
        NativeFrameRoute::ParkedSelected { target_id }
        | NativeFrameRoute::ParkedParked { target_id } => Some(target_id),
    }
}

async fn coordinate_native_document_adoption(
    source: &mut NativeEngine,
    destination: &mut NativeEngine,
    source_frame_id: &str,
    destination_frame_id: &str,
    source_generation: u32,
    destination_generation: u32,
    transfers: &[NativeNodeSubtreeTransfer],
) -> Result<(), BrowserBackendError> {
    if source.frame_owner_id() != source_frame_id
        || destination.frame_owner_id() != destination_frame_id
        || source_frame_id == destination_frame_id
        || source.document_generation().map_err(native_error)? != source_generation
        || destination.document_generation().map_err(native_error)? != destination_generation
    {
        return Err(BrowserBackendError::SelectionFailed {
            reason: "native node transfer owner or document generation is stale".into(),
        });
    }

    let source_before = source.document_transfer_draft();
    let destination_before = destination.document_transfer_draft();
    let mut source_candidate = source_before.clone();
    let mut destination_candidate = destination_before.clone();
    source_candidate
        .transfer_script_nodes_to(&mut destination_candidate, transfers)
        .map_err(native_error)?;
    source
        .validate_document_transfer_candidate(&source_candidate)
        .map_err(native_error)?;
    destination
        .validate_document_transfer_candidate(&destination_candidate)
        .map_err(native_error)?;

    let source_sync = source
        .synchronize_document_transfer_snapshot(&source_candidate)
        .await;
    let destination_sync = if source_sync.is_ok() {
        destination
            .synchronize_document_transfer_snapshot(&destination_candidate)
            .await
    } else {
        Ok(())
    };
    if let Err(error) = source_sync.and(destination_sync) {
        let source_restore = source
            .synchronize_document_transfer_snapshot(&source_before)
            .await;
        let destination_restore = destination
            .synchronize_document_transfer_snapshot(&destination_before)
            .await;
        if source_restore.is_err() || destination_restore.is_err() {
            return Err(BrowserBackendError::Lifecycle {
                operation: "same-origin node adoption".into(),
                state: "worker-rollback-failed".into(),
                reason: format!(
                    "transfer failed ({error}); restoring both content workers also failed"
                ),
            });
        }
        return Err(native_error(error));
    }

    source.publish_document_transfer_snapshot(source_candidate);
    destination.publish_document_transfer_snapshot(destination_candidate);
    Ok(())
}

impl NativeTargetState {
    fn new(active_target_id: String, active_name: Option<String>) -> Self {
        Self {
            active_target_id: Some(active_target_id.clone()),
            active_opener_id: None,
            active_name,
            active_frames: NativeFrameState::new(&active_target_id),
            parked: BTreeMap::new(),
            closed: BTreeMap::new(),
            window_handles: BTreeMap::new(),
            next_target_number: 1,
        }
    }

    fn target_count(&self) -> usize {
        self.parked.len() + usize::from(self.active_target_id.is_some())
    }

    fn next_target_id(&mut self) -> String {
        loop {
            let number = self.next_target_number;
            self.next_target_number = self.next_target_number.saturating_add(1);
            let candidate = format!("native-target-{number}");
            if self.active_target_id.as_deref() != Some(candidate.as_str())
                && !self.parked.contains_key(&candidate)
            {
                return candidate;
            }
        }
    }

    fn remember_closed_target(&mut self, target_id: String, url: String, name: String) {
        if self.closed.len() >= NATIVE_MAX_CLOSED_TARGETS
            && !self.closed.contains_key(&target_id)
            && let Some(oldest) = self.closed.keys().next().cloned()
        {
            self.closed.remove(&oldest);
        }
        self.closed
            .insert(target_id, NativeClosedTarget { url, name });
    }
}

/// Shared state for the semantic adapter and its runtime-owned event pump.
#[doc(hidden)]
pub struct NativeEngineBackendInner {
    profile: BackendProfile,
    engine: Mutex<NativeEngineOwner>,
    content_process_event_notify: Arc<tokio::sync::Notify>,
    async_effect_pump_stop_notify: Arc<tokio::sync::Notify>,
    async_effect_pump_stopped: Arc<AtomicBool>,
    async_effect_pump_started: AtomicBool,
    async_effect_pump_task: Mutex<Option<tokio::task::JoinHandle<()>>>,
    async_effect_pump_error: Mutex<Option<BrowserBackendError>>,
    pending_async_effect_notifications: Mutex<VecDeque<NativeContentAsyncEffectNotification>>,
    // An owner-turn notification must not overtake the browser request that created it.
    backend_operation_gate: Arc<tokio::sync::Mutex<()>>,
    dialog_control: NativeDialogControlPlane,
    targets: Mutex<NativeTargetState>,
    shared_workers: Mutex<NativeSharedWorkerCoordinator>,
    browser_effect_cursor: Mutex<NativeBrowserEffectSource>,
    page_message_port_routes: Mutex<BTreeMap<String, NativePageMessagePortRoute>>,
    navigation_control: Mutex<NativeNavigationControlState>,
    service_worker_client_sync: tokio::sync::Mutex<()>,
    #[cfg(test)]
    service_worker_client_publication_hook:
        Mutex<Option<Arc<NativeServiceWorkerPublicationTestHook>>>,
    #[cfg(test)]
    page_message_port_delivery_hook: Mutex<Option<Arc<NativePageMessagePortDeliveryTestHook>>>,
    #[cfg(test)]
    cookie_changes_delivery_hook: Mutex<Option<Arc<NativeCookieChangesDeliveryTestHook>>>,
}

/// Semantic adapter around the native browser's target-owned engine pool.
pub struct NativeEngineBackend {
    inner: Arc<NativeEngineBackendInner>,
    pump_handle: bool,
}

impl Deref for NativeEngineBackend {
    type Target = NativeEngineBackendInner;

    fn deref(&self) -> &Self::Target {
        &self.inner
    }
}

impl Drop for NativeEngineBackendInner {
    fn drop(&mut self) {
        request_async_effect_pump_shutdown(self);
    }
}

impl Drop for NativeEngineBackend {
    fn drop(&mut self) {
        if !self.pump_handle {
            request_async_effect_pump_shutdown(&self.inner);
        }
    }
}

fn request_async_effect_pump_shutdown(inner: &NativeEngineBackendInner) {
    inner
        .async_effect_pump_stopped
        .store(true, Ordering::Release);
    inner.async_effect_pump_stop_notify.notify_one();
    inner.content_process_event_notify.notify_one();
}

/// One atomic semantic/layout snapshot together with the frame that owns it.
/// The root frame is returned first, followed by attached descendants in
/// deterministic tree order.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NativeFrameInspectionSnapshot {
    pub frame_id: String,
    pub parent_id: Option<String>,
    pub inspection: NativeInspectionSnapshot,
}

/// Current native page identity plus the selected target/frame route, without
/// generating the agent-facing tree/layout inspection snapshot.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NativePageMetadataSnapshot {
    pub target_id: String,
    pub frame_id: String,
    pub page: NativePageMetadata,
}

impl NativeEngineBackend {
    pub fn new(config: NativeEngineConfig) -> Result<Self, BrowserBackendError> {
        Self::new_with_dialog_control(config, NativeDialogControlPlane::default())
    }

    pub(crate) fn new_with_dialog_control(
        config: NativeEngineConfig,
        dialog_control: NativeDialogControlPlane,
    ) -> Result<Self, BrowserBackendError> {
        let profile = Self::profile_for(env!("CARGO_PKG_VERSION"))?;
        let active_target_id = config.context_id.clone();
        let content_process_event_notify = Arc::new(tokio::sync::Notify::new());
        let mut engine =
            NativeEngine::new_with_browser_shared_workers(config, dialog_control.clone())
                .map_err(native_error)?;
        engine.set_content_process_event_notify(Arc::clone(&content_process_event_notify));
        let shared_workers = NativeSharedWorkerCoordinator::new(
            engine.clone_resource_loader(),
            engine.shared_cookie_jar(),
            Arc::clone(&content_process_event_notify),
        );
        let active_name = native_window_name(&engine.config().window_name);
        Ok(Self {
            inner: Arc::new(NativeEngineBackendInner {
                profile,
                engine: Mutex::new(Arc::new(tokio::sync::Mutex::new(engine))),
                content_process_event_notify,
                async_effect_pump_stop_notify: Arc::new(tokio::sync::Notify::new()),
                async_effect_pump_stopped: Arc::new(AtomicBool::new(false)),
                async_effect_pump_started: AtomicBool::new(false),
                async_effect_pump_task: Mutex::new(None),
                async_effect_pump_error: Mutex::new(None),
                pending_async_effect_notifications: Mutex::new(VecDeque::new()),
                backend_operation_gate: Arc::new(tokio::sync::Mutex::new(())),
                dialog_control,
                targets: Mutex::new(NativeTargetState::new(active_target_id, active_name)),
                shared_workers: Mutex::new(shared_workers),
                browser_effect_cursor: Mutex::new(NativeBrowserEffectSource::Popup),
                page_message_port_routes: Mutex::new(BTreeMap::new()),
                navigation_control: Mutex::new(NativeNavigationControlState {
                    next_id: 1,
                    active: None,
                }),
                service_worker_client_sync: tokio::sync::Mutex::new(()),
                #[cfg(test)]
                service_worker_client_publication_hook: Mutex::new(None),
                #[cfg(test)]
                page_message_port_delivery_hook: Mutex::new(None),
                #[cfg(test)]
                cookie_changes_delivery_hook: Mutex::new(None),
            }),
            pump_handle: false,
        })
    }

    pub(crate) fn start_async_effect_pump(&self) -> Result<(), BrowserBackendError> {
        if self
            .async_effect_pump_started
            .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
            .is_err()
        {
            return Err(BrowserBackendError::Lifecycle {
                operation: "start native asynchronous effect pump".into(),
                state: "already-started".into(),
                reason: "the native runtime event pump can only be started once".into(),
            });
        }

        let handle = tokio::runtime::Handle::try_current().map_err(|error| {
            self.async_effect_pump_started
                .store(false, Ordering::Release);
            BrowserBackendError::Lifecycle {
                operation: "start native asynchronous effect pump".into(),
                state: "runtime-unavailable".into(),
                reason: error.to_string(),
            }
        })?;
        let inner = Arc::downgrade(&self.inner);
        let notify = Arc::clone(&self.content_process_event_notify);
        let stop_notify = Arc::clone(&self.async_effect_pump_stop_notify);
        let stopped = Arc::clone(&self.async_effect_pump_stopped);
        let task_notify = Arc::clone(&notify);
        let task_stop_notify = Arc::clone(&stop_notify);
        let task_stopped = Arc::clone(&stopped);
        let task = tokio::spawn(async move {
            loop {
                if task_stopped.load(Ordering::Acquire) {
                    return;
                }
                let notified = task_notify.notified();
                if task_stopped.load(Ordering::Acquire) {
                    return;
                }
                notified.await;
                if task_stopped.load(Ordering::Acquire) {
                    return;
                }

                let Some(pump_inner) = inner.upgrade() else {
                    return;
                };
                let operation_gate = Arc::clone(&pump_inner.backend_operation_gate);
                drop(pump_inner);
                let operation_guard = tokio::select! {
                    biased;
                    _ = task_stop_notify.notified() => return,
                    guard = operation_gate.lock_owned() => guard,
                };
                if task_stopped.load(Ordering::Acquire) {
                    return;
                }

                let weak_inner = inner.clone();
                let blocking_handle = handle.clone();
                let pump_cancel_notify = Arc::clone(&task_stop_notify);
                let pump_result = tokio::task::spawn_blocking(move || {
                    let _operation_guard = operation_guard;
                    let inner = weak_inner.upgrade()?;
                    let backend = NativeEngineBackend {
                        inner,
                        pump_handle: true,
                    };
                    blocking_handle.block_on(run_native_async_effect_pump_operation(
                        &pump_cancel_notify,
                        backend.pump_pending_async_effect_notifications(),
                    ))
                })
                .await;

                let failure = match pump_result {
                    Ok(None) => return,
                    Ok(Some(Ok(()))) => continue,
                    Ok(Some(Err(_))) if task_stopped.load(Ordering::Acquire) => return,
                    Ok(Some(Err(error))) => error,
                    Err(error) => BrowserBackendError::Lifecycle {
                        operation: "native asynchronous effect pump".into(),
                        state: "task-failed".into(),
                        reason: error.to_string(),
                    },
                };
                if let Some(inner) = inner.upgrade()
                    && let Ok(mut slot) = inner.async_effect_pump_error.lock()
                    && slot.is_none()
                {
                    *slot = Some(failure);
                }
                stopped.store(true, Ordering::Release);
                notify.notify_one();
                return;
            }
        });

        let mut task_slot = self
            .async_effect_pump_task
            .lock()
            .map_err(|_| poisoned_lock_error(BackendOperation::Initialize, "native event pump"))?;
        *task_slot = Some(task);
        Ok(())
    }

    async fn stop_async_effect_pump(&self) -> Result<(), BrowserBackendError> {
        request_async_effect_pump_shutdown(&self.inner);
        let task = self
            .async_effect_pump_task
            .lock()
            .map_err(|_| poisoned_lock_error(BackendOperation::Close, "native event pump"))?
            .take();
        if let Some(task) = task {
            task.await.map_err(|error| BrowserBackendError::Lifecycle {
                operation: "stop native asynchronous effect pump".into(),
                state: "task-failed".into(),
                reason: error.to_string(),
            })?;
        }
        Ok(())
    }

    fn check_async_effect_pump_error(&self) -> Result<(), BrowserBackendError> {
        let error = self
            .async_effect_pump_error
            .lock()
            .map_err(|_| poisoned_lock_error(BackendOperation::Effects, "native event pump"))?
            .clone();
        error.map_or(Ok(()), Err)
    }

    async fn pump_pending_async_effect_notifications(&self) -> Result<(), BrowserBackendError> {
        let notifications = self.take_live_async_effect_notifications().await?;
        {
            let mut pending = self
                .pending_async_effect_notifications
                .lock()
                .map_err(|_| poisoned_lock_error(BackendOperation::Effects, "async effects"))?;
            if pending.len().saturating_add(notifications.len()) > MAX_NATIVE_ASYNC_EFFECT_OWNERS {
                return Err(BrowserBackendError::SelectionFailed {
                    reason: "native asynchronous effect queue exceeded its live-owner bound".into(),
                });
            }
            pending.extend(notifications);
        }

        loop {
            let notification = self
                .pending_async_effect_notifications
                .lock()
                .map_err(|_| poisoned_lock_error(BackendOperation::Effects, "async effects"))?
                .front()
                .cloned();
            let Some(notification) = notification else {
                break;
            };

            self.dispatch_async_effect_notification(&notification)
                .await?;

            let mut pending = self
                .pending_async_effect_notifications
                .lock()
                .map_err(|_| poisoned_lock_error(BackendOperation::Effects, "async effects"))?;
            let Some(accepted) = pending.pop_front() else {
                return Err(BrowserBackendError::Lifecycle {
                    operation: "native asynchronous effect pump".into(),
                    state: "queue-corrupt".into(),
                    reason: "accepted notification disappeared before acknowledgement".into(),
                });
            };
            if accepted != notification {
                return Err(BrowserBackendError::Lifecycle {
                    operation: "native asynchronous effect pump".into(),
                    state: "queue-corrupt".into(),
                    reason: "notification order changed before acknowledgement".into(),
                });
            }
        }
        self.pump_shared_worker_event_source_stream_events().await?;
        self.pump_shared_worker_websocket_stream_events().await
    }

    async fn pump_shared_worker_event_source_stream_events(
        &self,
    ) -> Result<(), BrowserBackendError> {
        loop {
            let event = {
                let mut coordinator = self.shared_workers.lock().map_err(|_| {
                    poisoned_lock_error(BackendOperation::Effects, "SharedWorker coordinator")
                })?;
                coordinator.event_source_stream_receiver.try_recv().ok()
            };
            let Some(event) = event else {
                return Ok(());
            };
            let queued = {
                let mut coordinator = self.shared_workers.lock().map_err(|_| {
                    poisoned_lock_error(BackendOperation::Effects, "SharedWorker coordinator")
                })?;
                dispatch_shared_worker_event_source_stream_event(&mut coordinator, event)
                    .await
                    .map_err(native_error)?;
                let cookie_changes = coordinator
                    .remember_cookie_changes()
                    .map_err(native_error)?;
                let mut queued = NativeQueuedBrowserEffects::default();
                if !cookie_changes.is_empty() {
                    queued
                        .6
                        .push(NativeWorkerCoordinatorEffect::SharedWorkerCookieChanges {
                            changes: cookie_changes,
                        });
                }
                queued
                    .6
                    .extend(take_shared_worker_page_messages(&mut coordinator));
                queued
            };
            self.process_pending_browser_effects((
                queued.0, queued.1, queued.2, queued.3, queued.4, queued.5, queued.6,
            ))
            .await?;
        }
    }

    async fn pump_shared_worker_websocket_stream_events(&self) -> Result<(), BrowserBackendError> {
        loop {
            let event = {
                let mut coordinator = self.shared_workers.lock().map_err(|_| {
                    poisoned_lock_error(BackendOperation::Effects, "SharedWorker coordinator")
                })?;
                coordinator.websocket_stream_receiver.try_recv().ok()
            };
            let Some(event) = event else {
                return Ok(());
            };
            let queued = {
                let mut coordinator = self.shared_workers.lock().map_err(|_| {
                    poisoned_lock_error(BackendOperation::Effects, "SharedWorker coordinator")
                })?;
                dispatch_shared_worker_websocket_stream_event(&mut coordinator, event)
                    .await
                    .map_err(native_error)?;
                let cookie_changes = coordinator
                    .remember_cookie_changes()
                    .map_err(native_error)?;
                let mut queued = NativeQueuedBrowserEffects::default();
                if !cookie_changes.is_empty() {
                    queued
                        .6
                        .push(NativeWorkerCoordinatorEffect::SharedWorkerCookieChanges {
                            changes: cookie_changes,
                        });
                }
                queued
                    .6
                    .extend(take_shared_worker_page_messages(&mut coordinator));
                queued
            };
            self.process_pending_browser_effects((
                queued.0, queued.1, queued.2, queued.3, queued.4, queued.5, queued.6,
            ))
            .await?;
        }
    }

    async fn take_live_async_effect_notifications(
        &self,
    ) -> Result<Vec<NativeContentAsyncEffectNotification>, BrowserBackendError> {
        // Snapshot stable owner handles while the topology is locked, then
        // release the global registry before waiting on any page owner.
        let owners = {
            let targets = self.lock_targets(BackendOperation::Effects)?;
            let mut owners = Vec::new();
            if targets.active_target_id.is_some() {
                owners.push(
                    self.engine
                        .lock()
                        .map_err(|_| poisoned_lock_error(BackendOperation::Effects, "engine"))?
                        .clone(),
                );
            }
            owners.extend(
                targets
                    .active_frames
                    .parked
                    .values()
                    .map(|frame| Arc::clone(&frame.engine)),
            );
            for target in targets.parked.values() {
                owners.push(Arc::clone(&target.engine));
                owners.extend(
                    target
                        .frames
                        .parked
                        .values()
                        .map(|frame| Arc::clone(&frame.engine)),
                );
            }
            owners
        };
        let mut notifications = Vec::new();
        for owner in owners {
            let mut engine = owner.lock_owned().await;
            notifications.extend(
                engine
                    .take_async_effect_notifications()
                    .map_err(native_error)?,
            );
        }

        if notifications.len() > MAX_NATIVE_ASYNC_EFFECT_OWNERS {
            return Err(BrowserBackendError::SelectionFailed {
                reason: "native content owners exceeded the asynchronous notification bound".into(),
            });
        }
        Ok(notifications)
    }

    async fn dispatch_async_effect_notification(
        &self,
        notification: &NativeContentAsyncEffectNotification,
    ) -> Result<(), BrowserBackendError> {
        let owner =
            {
                let targets = self.lock_targets(BackendOperation::Effects)?;
                let route = native_frame_route_in_state(&targets, &notification.frame_id)
                    .ok_or_else(|| BrowserBackendError::SelectionFailed {
                        reason: format!(
                            "native asynchronous effect owner {} / {} is no longer live",
                            notification.context_id, notification.frame_id
                        ),
                    })?;
                if native_frame_route_owner_id(&targets, &route)
                    != Some(notification.context_id.as_str())
                {
                    return Err(BrowserBackendError::SelectionFailed {
                        reason: format!(
                            "native asynchronous effect frame {} does not belong to context {}",
                            notification.frame_id, notification.context_id
                        ),
                    });
                }

                match route {
                    NativeFrameRoute::ActiveSelected => self
                        .engine
                        .lock()
                        .map_err(|_| poisoned_lock_error(BackendOperation::Effects, "engine"))?
                        .clone(),
                    NativeFrameRoute::ActiveParked => {
                        let frame = targets
                            .active_frames
                            .parked
                            .get(&notification.frame_id)
                            .ok_or_else(|| BrowserBackendError::SelectionFailed {
                                reason: "native asynchronous effect frame disappeared".into(),
                            })?;
                        Arc::clone(&frame.engine)
                    }
                    NativeFrameRoute::ParkedSelected { target_id } => {
                        let target = targets.parked.get(&target_id).ok_or_else(|| {
                            BrowserBackendError::SelectionFailed {
                                reason: "native asynchronous effect target disappeared".into(),
                            }
                        })?;
                        Arc::clone(&target.engine)
                    }
                    NativeFrameRoute::ParkedParked { target_id } => {
                        let target = targets.parked.get(&target_id).ok_or_else(|| {
                            BrowserBackendError::SelectionFailed {
                                reason: "native asynchronous effect target disappeared".into(),
                            }
                        })?;
                        let frame = target
                            .frames
                            .parked
                            .get(&notification.frame_id)
                            .ok_or_else(|| BrowserBackendError::SelectionFailed {
                                reason: "native asynchronous effect frame disappeared".into(),
                            })?;
                        Arc::clone(&frame.engine)
                    }
                }
            };
        let runtime = {
            let mut engine = owner.lock_owned().await;
            run_native_async_effect_turn(&mut engine, notification).await?
        };

        tracing::debug!(
            context_id = %notification.context_id,
            frame_id = %notification.frame_id,
            sequence = notification.sequence,
            "dispatching asynchronous native content effects"
        );
        self.sync_target_name(&notification.context_id, &runtime.window_name)?;
        self.process_selected_frame_events(&notification.frame_id, runtime.events)
            .await?;
        self.process_pending_frame_scripts(runtime.frame_scripts)
            .await?;
        self.process_pending_browser_effects((
            runtime.browser.0,
            runtime.browser.1,
            runtime.browser.2,
            runtime.browser.3,
            runtime.browser.4,
            runtime.browser.5,
            runtime.browser.6,
        ))
        .await?;
        self.synchronize_native_service_worker_clients().await?;
        Ok(())
    }

    pub(crate) fn current_revision(&self) -> Result<u64, BrowserBackendError> {
        Ok(self.try_lock_engine(BackendOperation::Evidence)?.revision())
    }

    pub(crate) fn pending_dialog_control(
        &self,
    ) -> Result<Option<NativePendingDialog>, BrowserBackendError> {
        self.dialog_control.pending().map_err(native_error)
    }

    pub fn native_dialog_controller(&self) -> Result<NativeDialogController, BrowserBackendError> {
        NativeDialogController::new(self.dialog_control.clone()).map_err(native_error)
    }

    pub(crate) fn resolve_dialog_control(
        &self,
        id: &str,
        accepted: bool,
        prompt_value: Option<String>,
    ) -> Result<Option<u64>, BrowserBackendError> {
        self.dialog_control
            .resolve(id, accepted, prompt_value)
            .map_err(native_error)
    }

    pub(crate) fn begin_navigation_control(
        &self,
        starting_revision: u64,
    ) -> Result<u64, BrowserBackendError> {
        let mut control = self
            .navigation_control
            .lock()
            .map_err(|_| poisoned_lock_error(BackendOperation::Navigate, "navigation control"))?;
        if control.active.is_some() {
            return Err(BrowserBackendError::Lifecycle {
                operation: "navigate".into(),
                state: "busy".into(),
                reason: "another native navigation control is already active".into(),
            });
        }
        let id = control.next_id;
        control.next_id =
            control
                .next_id
                .checked_add(1)
                .ok_or_else(|| BrowserBackendError::Lifecycle {
                    operation: "navigate".into(),
                    state: "exhausted".into(),
                    reason: "native navigation control identifiers are exhausted".into(),
                })?;
        let cancellation = NativeNavigationCancellation::new();
        control.active = Some(ActiveNativeNavigation {
            id,
            starting_revision,
            cancellation: cancellation.clone(),
        });
        Ok(id)
    }

    pub(crate) fn active_navigation_revision(&self) -> Result<Option<u64>, BrowserBackendError> {
        let control = self
            .navigation_control
            .lock()
            .map_err(|_| poisoned_lock_error(BackendOperation::Navigate, "navigation control"))?;
        Ok(control
            .active
            .as_ref()
            .map(|active| active.starting_revision))
    }

    pub(crate) fn cancel_active_navigation(
        &self,
        expected_revision: u64,
    ) -> Result<Option<NativeNavigationCancellation>, BrowserBackendError> {
        let control = self
            .navigation_control
            .lock()
            .map_err(|_| poisoned_lock_error(BackendOperation::Navigate, "navigation control"))?;
        let Some(active) = control.active.as_ref() else {
            return Ok(None);
        };
        if active.starting_revision != expected_revision
            || (!active.cancellation.request_cancel() && !active.cancellation.is_cancelled())
        {
            return Ok(None);
        }
        Ok(Some(active.cancellation.clone()))
    }

    pub(crate) fn finish_navigation_control(&self, id: u64) {
        if let Ok(mut control) = self.navigation_control.lock()
            && control
                .active
                .as_ref()
                .is_some_and(|active| active.id == id)
        {
            control.active = None;
        }
    }

    fn active_navigation_cancellation(
        &self,
    ) -> Result<Option<NativeNavigationCancellation>, BrowserBackendError> {
        let control = self
            .navigation_control
            .lock()
            .map_err(|_| poisoned_lock_error(BackendOperation::Navigate, "navigation control"))?;
        Ok(control
            .active
            .as_ref()
            .map(|active| active.cancellation.clone()))
    }

    pub fn profile(&self) -> &BackendProfile {
        &self.profile
    }

    /// Return the current bounded semantic tree from the engine owner.
    pub fn semantic_nodes(
        &self,
    ) -> Result<Vec<super::native_engine::NativeSemanticNode>, BrowserBackendError> {
        self.try_lock_engine(BackendOperation::Evidence)?
            .semantic_nodes()
            .map_err(native_error)
    }

    /// Capture the current logical native surface as PNG bytes.
    pub fn capture_png(&self) -> Result<Vec<u8>, BrowserBackendError> {
        let targets = self.lock_targets(BackendOperation::Capture)?;
        let engine = self.try_lock_engine_raw(BackendOperation::Capture)?;
        let frame_id = targets.active_frames.active_frame_id.clone();
        capture_native_frame_surface(&engine, &targets.active_frames, &frame_id)
            .and_then(|surface| surface.to_png().map_err(native_error))
    }

    /// Return a bounded decoded audio clip for explicit client-side playback.
    pub fn capture_audio_clip(
        &self,
    ) -> Result<Option<super::native_engine::NativeAudioClip>, BrowserBackendError> {
        let _targets = self.lock_targets(BackendOperation::Capture)?;
        self.try_lock_engine_raw(BackendOperation::Capture)?
            .capture_audio_clip()
            .map_err(native_error)
    }

    /// Discover current child browsing contexts and capture the selected
    /// frame with every visible descendant frame composited into its owner.
    /// The asynchronous form is used by normal Glass operations so a caller
    /// does not need to discover frames before requesting a screenshot.
    pub async fn capture_png_async(&self) -> Result<Vec<u8>, BrowserBackendError> {
        let capture = self
            .capture_visual(&VisualCaptureOptions::default())
            .await?;
        base64::engine::general_purpose::STANDARD
            .decode(capture.data.as_bytes())
            .map_err(|error| BrowserBackendError::InvalidConfiguration {
                field: "native capture payload".into(),
                reason: error.to_string(),
            })
    }

    /// Capture the selected native frame using the shared visual-capture
    /// contract. The native renderer keeps composition, clipping, scaling,
    /// and encoding in one operation so metadata describes the bytes that
    /// were actually written.
    pub async fn capture_visual(
        &self,
        options: &VisualCaptureOptions,
    ) -> Result<VisualCapture, BrowserBackendError> {
        crate::browser::session::validate_visual_options(options).map_err(|error| {
            BrowserBackendError::InvalidConfiguration {
                field: "visual capture".into(),
                reason: error.to_string(),
            }
        })?;
        self.synchronize_native_service_worker_clients().await?;
        let mut targets = self.lock_targets(BackendOperation::Capture)?;
        let mut engine = self.lock_engine_raw(BackendOperation::Capture).await?;
        let target_id =
            targets
                .active_target_id
                .clone()
                .ok_or_else(|| BrowserBackendError::Lifecycle {
                    operation: "capture".into(),
                    state: "no-target-selected".into(),
                    reason: "select an available native page target before capture".into(),
                })?;
        let frame_id = targets.active_frames.active_frame_id.clone();
        reconcile_native_frames(&mut targets.active_frames, &mut engine).await?;

        let target_node = options
            .target
            .as_deref()
            .map(|locator| engine.resolve_target(locator))
            .transpose()
            .map_err(native_error)?;
        let base_layout = engine.layout().map_err(native_error)?;
        let expanded_viewport = (options.full_page || target_node.is_some())
            .then(|| full_page_capture_viewport(&base_layout))
            .transpose()?;
        let layout = match expanded_viewport {
            Some(viewport) => engine
                .layout_at_viewport(viewport, NativePoint { x: 0, y: 0 })
                .map_err(native_error)?,
            None => base_layout,
        };
        let mut surface = capture_native_frame_surface_with_viewport(
            &engine,
            &targets.active_frames,
            &frame_id,
            expanded_viewport,
        )?;

        let effective_clip = if let Some(node_id) = target_node {
            let rect = layout
                .boxes
                .iter()
                .find(|layout_box| layout_box.node_id == node_id)
                .map(|layout_box| layout_box.rect)
                .ok_or_else(|| BrowserBackendError::SelectionFailed {
                    reason: "native visual target has no layout box".into(),
                })?;
            let clip = VisualClip {
                x: f64::from(rect.x),
                y: f64::from(rect.y),
                width: f64::from(rect.width),
                height: f64::from(rect.height),
            };
            surface = surface.crop(rect).map_err(native_error)?;
            Some(clip)
        } else if let Some(clip) = options.clip {
            let rect = native_capture_rect(clip)?;
            surface = surface.crop(rect).map_err(native_error)?;
            Some(clip)
        } else {
            None
        };
        surface = surface.scale_nearest(options.scale).map_err(native_error)?;
        let width = surface.width();
        let height = surface.height();
        let bytes = match options.format {
            VisualFormat::Png => surface.to_png(),
            VisualFormat::Jpeg => surface.to_jpeg(options.quality.unwrap_or(80)),
            VisualFormat::Webp => surface.to_webp(options.quality),
        }
        .map_err(native_error)?;
        let data = base64::engine::general_purpose::STANDARD.encode(&bytes);
        Ok(VisualCapture {
            data,
            metadata: VisualCaptureMetadata {
                format: options.format,
                width: usize::try_from(width).unwrap_or(usize::MAX),
                height: usize::try_from(height).unwrap_or(usize::MAX),
                encoded_bytes: bytes.len(),
                device_scale_factor: f64::from(engine.config().viewport.device_scale_factor_milli)
                    / 1000.0,
                scale: options.scale,
                full_page: options.full_page,
                clip: effective_clip,
                target_id,
                frame_id,
            },
        })
    }

    /// Route a point click through the currently selected frame tree when the
    /// point lands on a live embedded browsing context. A `None` result means
    /// that the point belongs to the selected document and should continue
    /// through the ordinary action path.
    async fn dispatch_point_click(
        &self,
        context_id: &str,
        target: &str,
        modifiers: u8,
    ) -> Result<Option<BackendResponse>, BrowserBackendError> {
        let Some((x, y)) = parse_point_target(target).map_err(native_error)? else {
            return Ok(None);
        };
        let (target_id, root_frame_id, engine_owner, mut frames) =
            {
                let targets = self.lock_targets(BackendOperation::Action)?;
                let target_id = targets.active_target_id.clone().ok_or_else(|| {
                    BrowserBackendError::Lifecycle {
                        operation: "action".into(),
                        state: "no-target-selected".into(),
                        reason: "select an available native page target before clicking".into(),
                    }
                })?;
                require_context_id(context_id, &target_id)?;
                let engine_owner = self
                    .engine
                    .lock()
                    .map_err(|_| poisoned_lock_error(BackendOperation::Action, "engine"))?
                    .clone();
                (
                    target_id,
                    targets.active_frames.active_frame_id.clone(),
                    engine_owner,
                    targets.active_frames.clone(),
                )
            };
        let mut engine = engine_owner.clone().lock_owned().await;
        reconcile_native_frames(&mut frames, &mut engine).await?;
        let point_target = find_native_point_frame(&frames, &root_frame_id, &engine, x, y, 0)?;
        drop(engine);
        {
            let mut targets = self.lock_targets(BackendOperation::Action)?;
            let current_engine = self
                .engine
                .lock()
                .map_err(|_| poisoned_lock_error(BackendOperation::Action, "engine"))?
                .clone();
            if targets.active_target_id.as_deref() != Some(target_id.as_str())
                || !Arc::ptr_eq(&current_engine, &engine_owner)
            {
                return Err(BrowserBackendError::SelectionFailed {
                    reason: "active native target changed during point routing".into(),
                });
            }
            targets.active_frames = frames;
        }
        let Some((frame_id, local_x, local_y)) = point_target else {
            return Ok(None);
        };

        let route =
            self.frame_route(&frame_id)?
                .ok_or_else(|| BrowserBackendError::SelectionFailed {
                    reason: "native point target frame disappeared before action dispatch".into(),
                })?;
        let target = format!("point={local_x},{local_y}");
        let action = if modifiers == 0 {
            NativeAction::Click { target }
        } else {
            NativeAction::ClickWithModifiers { target, modifiers }
        };
        let proxy_updates = self.window_proxy_updates(&frame_id).await?;
        let (revision, accepted, runtime_effects, owner_id) = self
            .apply_action_to_native_frame(route, &frame_id, action, &proxy_updates)
            .await?;
        self.sync_target_name(&owner_id, &runtime_effects.window_name)?;
        if accepted {
            self.set_active_frame_focus(&frame_id)?;
        }
        self.process_selected_frame_events(&frame_id, runtime_effects.events)
            .await?;
        self.process_pending_frame_scripts(runtime_effects.frame_scripts)
            .await?;
        self.process_pending_browser_effects((
            runtime_effects.browser.0,
            runtime_effects.browser.1,
            runtime_effects.browser.2,
            runtime_effects.browser.3,
            runtime_effects.browser.4,
            runtime_effects.browser.5,
            runtime_effects.browser.6,
        ))
        .await?;
        Ok(Some(BackendResponse::Action(ActionResult {
            context_id: context_id.to_owned(),
            revision,
            accepted,
        })))
    }

    /// Resolve a targeted semantic action through the selected frame subtree.
    /// A `None` result keeps the ordinary selected-frame dispatcher in charge;
    /// a child match is applied through the same route/effect pipeline as a
    /// point-routed action.
    async fn dispatch_locator_action(
        &self,
        context_id: &str,
        action: &SemanticAction,
    ) -> Result<Option<BackendResponse>, BrowserBackendError> {
        // `point=` is a click coordinate, not a semantic locator. Child-frame
        // routing gets the first chance to claim it in `dispatch_point_click`;
        // when the point belongs to the selected document (or misses the
        // viewport), leave it for the ordinary native action path so the
        // engine can perform hit testing and return a typed action error.
        if matches!(
            action,
            SemanticAction::Click { target }
                | SemanticAction::ClickWithModifiers { target, .. }
                if target.starts_with("point=")
        ) {
            return Ok(None);
        }
        let native_action = match action {
            SemanticAction::Click { target } => NativeAction::Click {
                target: target.clone(),
            },
            SemanticAction::ClickWithModifiers { target, modifiers } => {
                NativeAction::ClickWithModifiers {
                    target: target.clone(),
                    modifiers: modifiers.native_mask(),
                }
            }
            SemanticAction::DoubleClick { target } => NativeAction::DoubleClick {
                target: target.clone(),
            },
            SemanticAction::Hover { target } => NativeAction::Hover {
                target: target.clone(),
            },
            SemanticAction::Drag {
                source,
                destination,
            } => NativeAction::Drag {
                source: source.clone(),
                destination: destination.clone(),
            },
            SemanticAction::Type { target, text } => NativeAction::Type {
                target: target.clone(),
                text: text.clone(),
            },
            SemanticAction::Clear { target } => NativeAction::Clear {
                target: target.clone(),
            },
            SemanticAction::Check { target } => NativeAction::Check {
                target: target.clone(),
            },
            SemanticAction::Uncheck { target } => NativeAction::Uncheck {
                target: target.clone(),
            },
            SemanticAction::Select { target, value } => NativeAction::Select {
                target: target.clone(),
                value: value.clone(),
            },
            _ => return Ok(None),
        };
        let locator_targets = match action {
            SemanticAction::Click { target }
            | SemanticAction::ClickWithModifiers { target, .. }
            | SemanticAction::DoubleClick { target }
            | SemanticAction::Hover { target }
            | SemanticAction::Type { target, .. }
            | SemanticAction::Clear { target }
            | SemanticAction::Check { target }
            | SemanticAction::Uncheck { target }
            | SemanticAction::Select { target, .. } => vec![target.as_str()],
            SemanticAction::Drag {
                source,
                destination,
            } => vec![source.as_str(), destination.as_str()],
            _ => return Ok(None),
        };
        let frame_id = {
            let mut targets = self.lock_targets(BackendOperation::Action)?;
            let active_context_id =
                targets
                    .active_target_id
                    .clone()
                    .ok_or_else(|| BrowserBackendError::Lifecycle {
                        operation: "action".into(),
                        state: "no-target-selected".into(),
                        reason: "select an available native page target before acting".into(),
                    })?;
            require_context_id(context_id, &active_context_id)?;
            let mut engine = self.lock_engine_raw(BackendOperation::Action).await?;
            let root_frame_id = targets.active_frames.active_frame_id.clone();
            reconcile_native_frames(&mut targets.active_frames, &mut engine).await?;
            let candidate_frame_ids = std::iter::once(root_frame_id.clone())
                .chain(targets.active_frames.descendant_ids(&root_frame_id))
                .collect::<Vec<_>>();
            let mut matches = Vec::new();
            let mut first_error = None;
            for candidate_id in candidate_frame_ids {
                let result = if candidate_id == root_frame_id {
                    locator_targets
                        .iter()
                        .try_for_each(|target| engine.resolve_target(target).map(|_| ()))
                } else {
                    let Some(frame) = targets.active_frames.parked.get(&candidate_id) else {
                        first_error.get_or_insert(NativeEngineError::DetachedTarget);
                        continue;
                    };
                    let frame_engine = lock_native_engine_owner(&frame.engine).await;
                    locator_targets
                        .iter()
                        .try_for_each(|target| frame_engine.resolve_target(target).map(|_| ()))
                };
                match result {
                    Ok(_) => matches.push(candidate_id),
                    Err(NativeEngineError::TargetNotFound) => {}
                    Err(error) => {
                        first_error.get_or_insert(error);
                    }
                }
            }
            if let Some(error) = first_error {
                return Err(native_error(error));
            }
            if matches.len() > 1 {
                return Err(BrowserBackendError::UnsupportedOperation {
                    operation: "action".into(),
                    reason: format!(
                        "native semantic locator matched {} frame documents; exactly one is required",
                        matches.len()
                    ),
                });
            }
            matches.into_iter().next()
        };
        let Some(frame_id) = frame_id else {
            return Ok(None);
        };
        let root_frame_id = self.active_frame_id()?;
        if frame_id == root_frame_id {
            return Ok(None);
        }
        let route =
            self.frame_route(&frame_id)?
                .ok_or_else(|| BrowserBackendError::SelectionFailed {
                    reason: "native locator target frame disappeared before action dispatch".into(),
                })?;
        let proxy_updates = self.window_proxy_updates(&frame_id).await?;
        let (revision, accepted, runtime_effects, owner_id) = self
            .apply_action_to_native_frame(route, &frame_id, native_action, &proxy_updates)
            .await?;
        self.sync_target_name(&owner_id, &runtime_effects.window_name)?;
        if accepted {
            self.set_active_frame_focus(&frame_id)?;
        }
        self.process_selected_frame_events(&frame_id, runtime_effects.events)
            .await?;
        self.process_pending_frame_scripts(runtime_effects.frame_scripts)
            .await?;
        self.process_pending_browser_effects((
            runtime_effects.browser.0,
            runtime_effects.browser.1,
            runtime_effects.browser.2,
            runtime_effects.browser.3,
            runtime_effects.browser.4,
            runtime_effects.browser.5,
            runtime_effects.browser.6,
        ))
        .await?;
        Ok(Some(BackendResponse::Action(ActionResult {
            context_id: context_id.to_owned(),
            revision,
            accepted,
        })))
    }

    /// Dispatch a semantic action to the frame selected by a fresh semantic
    /// candidate. This preserves local revisioned node references while
    /// preventing an identical reference in another frame from being chosen.
    pub async fn action_in_frame(
        &self,
        context_id: &str,
        frame_id: &str,
        action: SemanticAction,
    ) -> Result<ActionResult, BrowserBackendError> {
        let native_action = match action {
            SemanticAction::Click { target } => NativeAction::Click { target },
            SemanticAction::ClickWithModifiers { target, modifiers } => {
                NativeAction::ClickWithModifiers {
                    target,
                    modifiers: modifiers.native_mask(),
                }
            }
            SemanticAction::DoubleClick { target } => NativeAction::DoubleClick { target },
            SemanticAction::Hover { target } => NativeAction::Hover { target },
            SemanticAction::Drag {
                source,
                destination,
            } => NativeAction::Drag {
                source,
                destination,
            },
            SemanticAction::Type { target, text } => NativeAction::Type { target, text },
            SemanticAction::Clear { target } => NativeAction::Clear { target },
            SemanticAction::Check { target } => NativeAction::Check { target },
            SemanticAction::Uncheck { target } => NativeAction::Uncheck { target },
            SemanticAction::Select { target, value } => NativeAction::Select { target, value },
            SemanticAction::KeyDown { key } => NativeAction::KeyDown { key },
            SemanticAction::KeyUp { key } => NativeAction::KeyUp { key },
            SemanticAction::Shortcut { shortcut } => NativeAction::Shortcut { shortcut },
            SemanticAction::KeyPress { key } => NativeAction::KeyPress { key },
            SemanticAction::Scroll { delta_x, delta_y } => {
                NativeAction::Scroll { delta_x, delta_y }
            }
            SemanticAction::ScrollTarget {
                target,
                delta_x,
                delta_y,
            } => NativeAction::ScrollTarget {
                target,
                delta_x,
                delta_y,
            },
        };
        {
            let mut targets = self.lock_targets(BackendOperation::Action)?;
            let active_context_id =
                targets
                    .active_target_id
                    .clone()
                    .ok_or_else(|| BrowserBackendError::Lifecycle {
                        operation: "action".into(),
                        state: "no-target-selected".into(),
                        reason: "select an available native page target before acting".into(),
                    })?;
            require_context_id(context_id, &active_context_id)?;
            validate_native_topology_id(frame_id)?;
            let mut engine = self.lock_engine_raw(BackendOperation::Action).await?;
            let root_frame_id = targets.active_frames.active_frame_id.clone();
            reconcile_native_frames(&mut targets.active_frames, &mut engine).await?;
            if frame_id != root_frame_id && !targets.active_frames.parked.contains_key(frame_id) {
                return Err(BrowserBackendError::SelectionFailed {
                    reason: "native semantic frame is no longer attached; inspect again".into(),
                });
            }
        }
        let route =
            self.frame_route(frame_id)?
                .ok_or_else(|| BrowserBackendError::SelectionFailed {
                    reason: "native semantic frame disappeared before action dispatch".into(),
                })?;
        let proxy_updates = self.window_proxy_updates(frame_id).await?;
        let (revision, accepted, runtime_effects, owner_id) = self
            .apply_action_to_native_frame(route, frame_id, native_action, &proxy_updates)
            .await?;
        self.sync_target_name(&owner_id, &runtime_effects.window_name)?;
        if accepted {
            self.set_active_frame_focus(frame_id)?;
        }
        self.process_selected_frame_events(frame_id, runtime_effects.events)
            .await?;
        self.process_pending_frame_scripts(runtime_effects.frame_scripts)
            .await?;
        self.process_pending_browser_effects((
            runtime_effects.browser.0,
            runtime_effects.browser.1,
            runtime_effects.browser.2,
            runtime_effects.browser.3,
            runtime_effects.browser.4,
            runtime_effects.browser.5,
            runtime_effects.browser.6,
        ))
        .await?;
        Ok(ActionResult {
            context_id: context_id.to_owned(),
            revision,
            accepted,
        })
    }

    /// Upload bounded in-memory file objects to one exact native frame.
    /// Unlike pointer and keyboard actions, file selection does not require a
    /// visible hit target and therefore does not update the focused frame.
    pub async fn upload_files_in_frame(
        &self,
        context_id: &str,
        frame_id: &str,
        target: &str,
        files: Vec<NativeFile>,
    ) -> Result<ActionResult, BrowserBackendError> {
        NativeFile::validate_many(&files).map_err(native_error)?;
        {
            let mut targets = self.lock_targets(BackendOperation::Action)?;
            let active_context_id =
                targets
                    .active_target_id
                    .clone()
                    .ok_or_else(|| BrowserBackendError::Lifecycle {
                        operation: "upload".into(),
                        state: "no-target-selected".into(),
                        reason: "select an available native page target before uploading".into(),
                    })?;
            require_context_id(context_id, &active_context_id)?;
            validate_native_topology_id(frame_id)?;
            let mut engine = self.lock_engine_raw(BackendOperation::Action).await?;
            let root_frame_id = targets.active_frames.active_frame_id.clone();
            reconcile_native_frames(&mut targets.active_frames, &mut engine).await?;
            if frame_id != root_frame_id && !targets.active_frames.parked.contains_key(frame_id) {
                return Err(BrowserBackendError::SelectionFailed {
                    reason: "native upload frame is no longer attached; inspect again".into(),
                });
            }
        }
        let route =
            self.frame_route(frame_id)?
                .ok_or_else(|| BrowserBackendError::SelectionFailed {
                    reason: "native upload frame disappeared before action dispatch".into(),
                })?;
        let proxy_updates = self.window_proxy_updates(frame_id).await?;
        let (revision, accepted, runtime_effects, owner_id) = self
            .apply_action_to_native_frame(
                route,
                frame_id,
                NativeAction::Upload {
                    target: target.to_owned(),
                    files,
                },
                &proxy_updates,
            )
            .await?;
        self.sync_target_name(&owner_id, &runtime_effects.window_name)?;
        self.process_selected_frame_events(frame_id, runtime_effects.events)
            .await?;
        self.process_pending_frame_scripts(runtime_effects.frame_scripts)
            .await?;
        self.process_pending_browser_effects((
            runtime_effects.browser.0,
            runtime_effects.browser.1,
            runtime_effects.browser.2,
            runtime_effects.browser.3,
            runtime_effects.browser.4,
            runtime_effects.browser.5,
            runtime_effects.browser.6,
        ))
        .await?;
        Ok(ActionResult {
            context_id: context_id.to_owned(),
            revision,
            accepted,
        })
    }

    async fn apply_action_to_native_frame(
        &self,
        route: NativeFrameRoute,
        frame_id: &str,
        action: NativeAction,
        proxy_updates: &[NativeWindowProxyUpdate],
    ) -> Result<(u64, bool, NativeFrameRuntimeEffects, String), BrowserBackendError> {
        let frame_script_context = if matches!(
            &route,
            NativeFrameRoute::ActiveSelected | NativeFrameRoute::ActiveParked
        ) {
            self.frame_script_context_for_active_target_frame(frame_id)
                .await?
        } else {
            None
        };
        match route {
            NativeFrameRoute::ActiveSelected => {
                let mut engine = self.lock_engine_raw(BackendOperation::Action).await?;
                engine.set_frame_script_context(frame_script_context);
                engine
                    .sync_window_proxies(proxy_updates)
                    .await
                    .map_err(native_error)?;
                let previous_revision = engine.revision();
                let outcome = engine.action_async(action).await.map_err(native_error)?;
                let runtime = take_native_frame_runtime_effects(&mut engine, previous_revision)?;
                let owner_id = engine.config().context_id.clone();
                Ok((outcome.revision, outcome.accepted, runtime, owner_id))
            }
            NativeFrameRoute::ActiveParked => {
                let (owner_id, frame_owner) = {
                    let targets = self.lock_targets(BackendOperation::Action)?;
                    let owner_id = targets.active_target_id.clone().ok_or_else(|| {
                        BrowserBackendError::SelectionFailed {
                            reason: "native frame owner target disappeared during point dispatch"
                                .into(),
                        }
                    })?;
                    let frame_owner = targets
                        .active_frames
                        .parked
                        .get(frame_id)
                        .map(|frame| Arc::clone(&frame.engine))
                        .ok_or_else(|| BrowserBackendError::SelectionFailed {
                            reason: "native point target frame disappeared during action dispatch"
                                .into(),
                        })?;
                    (owner_id, frame_owner)
                };
                let mut frame_engine = lock_native_engine_owner(&frame_owner).await;
                frame_engine.set_frame_script_context(frame_script_context);
                frame_engine
                    .sync_window_proxies(proxy_updates)
                    .await
                    .map_err(native_error)?;
                let previous_revision = frame_engine.revision();
                let outcome = frame_engine
                    .action_async(action)
                    .await
                    .map_err(native_error)?;
                let runtime =
                    take_native_frame_runtime_effects(&mut frame_engine, previous_revision)?;
                Ok((outcome.revision, outcome.accepted, runtime, owner_id))
            }
            NativeFrameRoute::ParkedSelected { target_id } => {
                let target_owner = {
                    let targets = self.lock_targets(BackendOperation::Action)?;
                    targets
                        .parked
                        .get(&target_id)
                        .map(|target| Arc::clone(&target.engine))
                        .ok_or_else(|| BrowserBackendError::SelectionFailed {
                            reason: "native frame owner target disappeared during point dispatch"
                                .into(),
                        })?
                };
                let mut target_engine = lock_native_engine_owner(&target_owner).await;
                target_engine
                    .sync_window_proxies(proxy_updates)
                    .await
                    .map_err(native_error)?;
                let previous_revision = target_engine.revision();
                let outcome = target_engine
                    .action_async(action)
                    .await
                    .map_err(native_error)?;
                let runtime =
                    take_native_frame_runtime_effects(&mut target_engine, previous_revision)?;
                Ok((outcome.revision, outcome.accepted, runtime, target_id))
            }
            NativeFrameRoute::ParkedParked { target_id } => {
                let frame_owner = {
                    let targets = self.lock_targets(BackendOperation::Action)?;
                    targets
                        .parked
                        .get(&target_id)
                        .and_then(|target| target.frames.parked.get(frame_id))
                        .map(|frame| Arc::clone(&frame.engine))
                        .ok_or_else(|| BrowserBackendError::SelectionFailed {
                            reason: "native point target frame disappeared during action dispatch"
                                .into(),
                        })?
                };
                let mut frame_engine = lock_native_engine_owner(&frame_owner).await;
                frame_engine
                    .sync_window_proxies(proxy_updates)
                    .await
                    .map_err(native_error)?;
                let previous_revision = frame_engine.revision();
                let outcome = frame_engine
                    .action_async(action)
                    .await
                    .map_err(native_error)?;
                let runtime =
                    take_native_frame_runtime_effects(&mut frame_engine, previous_revision)?;
                Ok((outcome.revision, outcome.accepted, runtime, target_id))
            }
        }
    }

    async fn dispatch_focused_frame_action(
        &self,
        context_id: &str,
        action: NativeAction,
    ) -> Result<Option<BackendResponse>, BrowserBackendError> {
        let frame_id =
            {
                let mut targets = self.lock_targets(BackendOperation::Action)?;
                let active_context_id = targets.active_target_id.clone().ok_or_else(|| {
                    BrowserBackendError::Lifecycle {
                        operation: "action".into(),
                        state: "no-target-selected".into(),
                        reason: "select an available native page target before key input".into(),
                    }
                })?;
                require_context_id(context_id, &active_context_id)?;
                let mut engine = self.lock_engine_raw(BackendOperation::Action).await?;
                let root_frame_id = targets.active_frames.active_frame_id.clone();
                reconcile_native_frames(&mut targets.active_frames, &mut engine).await?;
                let Some(focused_frame_id) = targets.active_frames.focused_frame_id.clone() else {
                    return Ok(None);
                };
                if focused_frame_id == root_frame_id
                    || !targets.active_frames.parked.contains_key(&focused_frame_id)
                {
                    return Ok(None);
                }
                focused_frame_id
            };
        let route =
            self.frame_route(&frame_id)?
                .ok_or_else(|| BrowserBackendError::SelectionFailed {
                    reason: "native focused frame disappeared before key dispatch".into(),
                })?;
        let proxy_updates = self.window_proxy_updates(&frame_id).await?;
        let (revision, accepted, runtime_effects, owner_id) = self
            .apply_action_to_native_frame(route, &frame_id, action, &proxy_updates)
            .await?;
        self.sync_target_name(&owner_id, &runtime_effects.window_name)?;
        self.process_selected_frame_events(&frame_id, runtime_effects.events)
            .await?;
        self.process_pending_frame_scripts(runtime_effects.frame_scripts)
            .await?;
        self.process_pending_browser_effects((
            runtime_effects.browser.0,
            runtime_effects.browser.1,
            runtime_effects.browser.2,
            runtime_effects.browser.3,
            runtime_effects.browser.4,
            runtime_effects.browser.5,
            runtime_effects.browser.6,
        ))
        .await?;
        Ok(Some(BackendResponse::Action(ActionResult {
            context_id: context_id.to_owned(),
            revision,
            accepted,
        })))
    }

    fn set_active_frame_focus(&self, frame_id: &str) -> Result<(), BrowserBackendError> {
        validate_native_topology_id(frame_id)?;
        let mut targets = self.lock_targets(BackendOperation::Action)?;
        if targets.active_target_id.is_none()
            || (targets.active_frames.active_frame_id != frame_id
                && !targets.active_frames.parked.contains_key(frame_id))
        {
            return Err(BrowserBackendError::SelectionFailed {
                reason: "native focus frame is no longer attached".into(),
            });
        }
        targets.active_frames.focused_frame_id = Some(frame_id.to_owned());
        Ok(())
    }

    /// Return a side-effect-free, revision-bound target preflight result.
    /// Locators are resolved across the selected frame subtree and the
    /// winning result records the owning frame for later exact dispatch.
    pub async fn preflight_target(
        &self,
        target: &str,
        action: NativePreflightAction,
    ) -> Result<NativeTargetPreflight, BrowserBackendError> {
        let mut targets = self.lock_targets(BackendOperation::Evidence)?;
        if targets.active_target_id.is_none() {
            return Err(BrowserBackendError::Lifecycle {
                operation: "evidence".into(),
                state: "no-target-selected".into(),
                reason: "select an available native page target before target preflight".into(),
            });
        }
        let mut engine = self.lock_engine_raw(BackendOperation::Evidence).await?;
        let root_frame_id = targets.active_frames.active_frame_id.clone();
        reconcile_native_frames(&mut targets.active_frames, &mut engine).await?;
        let frame_ids = std::iter::once(root_frame_id.clone())
            .chain(targets.active_frames.descendant_ids(&root_frame_id))
            .collect::<Vec<_>>();
        let mut matches = Vec::new();
        let mut fallback = None;
        for frame_id in frame_ids {
            let result = if frame_id == root_frame_id {
                engine
                    .preflight_target(target, action)
                    .map_err(native_error)?
            } else {
                let frame = targets.active_frames.parked.get(&frame_id).ok_or_else(|| {
                    BrowserBackendError::SelectionFailed {
                        reason: "native frame disappeared during target preflight".into(),
                    }
                })?;
                let frame_engine = lock_native_engine_owner(&frame.engine).await;
                frame_engine
                    .preflight_target(target, action)
                    .map_err(native_error)?
            };
            if result.unique {
                matches.push((frame_id, result));
            } else if result.error_kind
                != Some(super::native_engine::NativeTargetErrorKind::NotFound)
            {
                fallback.get_or_insert(result);
            }
        }

        if matches.len() > 1 {
            let revision = engine.revision();
            return Ok(NativeTargetPreflight {
                action,
                unique: false,
                node: None,
                actionable: None,
                actionability_reason: None,
                error_kind: Some(super::native_engine::NativeTargetErrorKind::Ambiguous),
                revision,
                frame_id: None,
                geometry: None,
                likely_navigation: false,
                likely_popup: false,
                likely_form_submit: false,
            });
        }
        if let Some((frame_id, mut result)) = matches.pop() {
            result.frame_id = Some(frame_id);
            return Ok(result);
        }
        Ok(fallback.unwrap_or_else(|| NativeTargetPreflight {
            action,
            unique: false,
            node: None,
            actionable: None,
            actionability_reason: None,
            error_kind: Some(super::native_engine::NativeTargetErrorKind::NotFound),
            revision: engine.revision(),
            frame_id: None,
            geometry: None,
            likely_navigation: false,
            likely_popup: false,
            likely_form_submit: false,
        }))
    }

    /// Return one atomic page/semantic/layout snapshot for agent discovery.
    pub fn inspection_snapshot(&self) -> Result<NativeInspectionSnapshot, BrowserBackendError> {
        self.try_lock_engine(BackendOperation::Evidence)?
            .inspection_snapshot()
            .map_err(native_error)
    }

    /// Read URL and title directly from the active root document without
    /// forcing CSS, layout, or semantic-node projection. Returns `None` when
    /// another native operation currently owns either state lock.
    pub fn try_page_metadata(
        &self,
    ) -> Result<Option<NativePageMetadataSnapshot>, BrowserBackendError> {
        match self.async_effect_pump_error.try_lock() {
            Ok(error) => {
                if let Some(error) = error.clone() {
                    return Err(error);
                }
            }
            Err(std::sync::TryLockError::WouldBlock) => return Ok(None),
            Err(std::sync::TryLockError::Poisoned(_)) => {
                return Err(poisoned_lock_error(
                    BackendOperation::Evidence,
                    "native event pump",
                ));
            }
        }
        let (target_id, frame_id) = {
            let targets = match self.targets.try_lock() {
                Ok(targets) => targets,
                Err(std::sync::TryLockError::WouldBlock) => return Ok(None),
                Err(std::sync::TryLockError::Poisoned(_)) => {
                    return Err(poisoned_lock_error(
                        BackendOperation::Evidence,
                        "target registry",
                    ));
                }
            };
            let Some(target_id) = targets.active_target_id.clone() else {
                return Err(BrowserBackendError::Lifecycle {
                    operation: "page metadata".into(),
                    state: "no-target-selected".into(),
                    reason: "select an available native page target before reading page metadata"
                        .into(),
                });
            };
            (target_id, targets.active_frames.active_frame_id.clone())
        };
        let owner = match self.engine.try_lock() {
            Ok(owner) => Arc::clone(&owner),
            Err(std::sync::TryLockError::WouldBlock) => return Ok(None),
            Err(std::sync::TryLockError::Poisoned(_)) => {
                return Err(poisoned_lock_error(BackendOperation::Evidence, "engine"));
            }
        };
        let engine = match owner.try_lock_owned() {
            Ok(engine) => engine,
            Err(_) => return Ok(None),
        };
        let page = engine.page_metadata().map_err(native_error)?;
        Ok(Some(NativePageMetadataSnapshot {
            target_id,
            frame_id,
            page,
        }))
    }

    /// Return bounded parser and presentation diagnostics for the active
    /// native document. Diagnostics are read-only and carry no page secrets.
    pub fn diagnostics(
        &self,
    ) -> Result<super::native_engine::NativeDiagnosticsSnapshot, BrowserBackendError> {
        self.try_lock_engine(BackendOperation::Evidence)?
            .diagnostics()
            .map_err(native_error)
    }

    /// Discover and snapshot the selected frame subtree under one registry
    /// lock. Each child remains an independent native document, but callers
    /// receive its owning frame identity alongside its revision-bound handles.
    pub async fn inspection_snapshots(
        &self,
    ) -> Result<Vec<NativeFrameInspectionSnapshot>, BrowserBackendError> {
        self.synchronize_native_service_worker_clients().await?;
        let mut targets = self.lock_targets(BackendOperation::Evidence)?;
        if targets.active_target_id.is_none() {
            return Err(BrowserBackendError::Lifecycle {
                operation: "evidence".into(),
                state: "no-target-selected".into(),
                reason: "select an available native page target before semantic inspection".into(),
            });
        }
        let mut engine = self.lock_engine_raw(BackendOperation::Evidence).await?;
        let root_frame_id = targets.active_frames.active_frame_id.clone();
        reconcile_native_frames(&mut targets.active_frames, &mut engine).await?;
        let frame_ids = std::iter::once(root_frame_id.clone())
            .chain(targets.active_frames.descendant_ids(&root_frame_id))
            .collect::<Vec<_>>();
        let mut snapshots = Vec::with_capacity(frame_ids.len());
        for frame_id in frame_ids {
            if frame_id == root_frame_id {
                snapshots.push(NativeFrameInspectionSnapshot {
                    frame_id,
                    parent_id: targets.active_frames.active_parent_id.clone(),
                    inspection: engine.inspection_snapshot().map_err(native_error)?,
                });
                continue;
            }
            let frame = targets.active_frames.parked.get(&frame_id).ok_or_else(|| {
                BrowserBackendError::SelectionFailed {
                    reason: "native frame disappeared during semantic inspection".into(),
                }
            })?;
            snapshots.push(NativeFrameInspectionSnapshot {
                frame_id,
                parent_id: frame.parent_id.clone(),
                inspection: lock_native_engine_owner(&frame.engine)
                    .await
                    .inspection_snapshot()
                    .map_err(native_error)?,
            });
        }
        Ok(snapshots)
    }

    pub async fn cookies(
        &self,
    ) -> Result<Vec<crate::browser::session::Cookie>, BrowserBackendError> {
        self.lock_engine(BackendOperation::Storage)
            .await?
            .cookies_async()
            .await
            .map_err(native_error)
    }

    pub async fn set_cookies(
        &self,
        cookies: &[crate::browser::session::Cookie],
    ) -> Result<(), BrowserBackendError> {
        self.lock_engine(BackendOperation::Storage)
            .await?
            .set_cookies_async(cookies)
            .await
            .map_err(native_error)
    }

    pub async fn clear_cookies(&self) -> Result<(), BrowserBackendError> {
        self.lock_engine(BackendOperation::Storage)
            .await?
            .clear_cookies_async()
            .await
            .map_err(native_error)
    }

    pub async fn set_network_conditions(
        &self,
        conditions: Option<&NetworkConditions>,
    ) -> Result<(), BrowserBackendError> {
        self.lock_engine(BackendOperation::Navigate)
            .await?
            .set_network_conditions_async(conditions)
            .await
            .map_err(native_error)
    }

    pub async fn set_cpu_throttling(&self, rate: Option<f64>) -> Result<(), BrowserBackendError> {
        self.lock_engine(BackendOperation::Script)
            .await?
            .set_cpu_throttling_async(rate)
            .await
            .map_err(native_error)
    }

    pub async fn set_user_agent(
        &self,
        user_agent: Option<&str>,
        accept_language: Option<&str>,
        platform: Option<&str>,
    ) -> Result<(), BrowserBackendError> {
        self.lock_engine(BackendOperation::Script)
            .await?
            .set_user_agent_async(user_agent, accept_language, platform)
            .await
            .map_err(native_error)
    }

    pub async fn set_geolocation(
        &self,
        location: Option<&GeoLocation>,
    ) -> Result<(), BrowserBackendError> {
        self.lock_engine(BackendOperation::Script)
            .await?
            .set_geolocation_async(location)
            .await
            .map_err(native_error)
    }

    pub async fn set_timezone(&self, timezone_id: Option<&str>) -> Result<(), BrowserBackendError> {
        self.lock_engine(BackendOperation::Script)
            .await?
            .set_timezone_async(timezone_id)
            .await
            .map_err(native_error)
    }

    pub async fn set_viewport(&self, viewport: Viewport) -> Result<(), BrowserBackendError> {
        self.lock_engine(BackendOperation::Script)
            .await?
            .set_viewport_async(viewport)
            .await
            .map_err(native_error)
    }

    pub async fn pending_dialog(
        &self,
    ) -> Result<Option<crate::browser::session::PendingDialog>, BrowserBackendError> {
        self.lock_engine(BackendOperation::Prompt)
            .await?
            .pending_dialog()
            .map_err(native_error)
    }

    pub fn network_quiet(
        &self,
        duration: std::time::Duration,
    ) -> Result<(bool, String), BrowserBackendError> {
        self.try_lock_engine(BackendOperation::Effects)?
            .network_quiet(duration)
            .map_err(native_error)
    }

    pub async fn wait_for_download(
        &self,
        destination: &std::path::Path,
        deadline: std::time::Duration,
    ) -> Result<crate::browser::session::DownloadOutcome, BrowserBackendError> {
        self.lock_engine(BackendOperation::Download)
            .await?
            .wait_for_download_async(destination, deadline)
            .await
            .map_err(native_error)
    }

    pub fn download_ids(&self) -> Result<Vec<String>, BrowserBackendError> {
        self.try_lock_engine(BackendOperation::Download)?
            .download_ids()
            .map_err(native_error)
    }

    pub async fn wait_for_download_id(
        &self,
        destination: &std::path::Path,
        deadline: std::time::Duration,
        download_id: &str,
    ) -> Result<crate::browser::session::DownloadOutcome, BrowserBackendError> {
        self.lock_engine(BackendOperation::Download)
            .await?
            .wait_for_download_id_async(destination, deadline, Some(download_id))
            .await
            .map_err(native_error)
    }

    pub fn cancel_download(&self, download_id: &str) -> Result<bool, BrowserBackendError> {
        self.try_lock_engine(BackendOperation::Download)?
            .cancel_download(download_id)
            .map_err(native_error)
    }

    pub fn completed_download_count(&self) -> Result<u64, BrowserBackendError> {
        self.try_lock_engine(BackendOperation::Download)?
            .completed_download_count()
            .map_err(native_error)
    }

    pub async fn resolve_dialog(
        &self,
        decision: PromptDecision,
    ) -> Result<PromptResult, BrowserBackendError> {
        self.lock_engine(BackendOperation::Prompt)
            .await?
            .resolve_dialog(decision)
            .map_err(native_error)
    }

    /// Project every target-owned native engine into the standard page-target
    /// contract. A parked target keeps its complete document and runtime state
    /// alive; selecting it only changes which owner receives subsequent work.
    pub fn list_targets(&self) -> Result<Vec<PageTargetInfo>, BrowserBackendError> {
        let targets = self.lock_targets(BackendOperation::Contexts)?;
        let mut projected = Vec::with_capacity(targets.target_count());
        if let Some(active_target_id) = targets.active_target_id.as_deref() {
            let engine = self.try_lock_engine_raw(BackendOperation::Contexts)?;
            projected.push(project_native_target(
                &engine,
                active_target_id,
                targets.active_opener_id.clone(),
                true,
            )?);
        }
        for (target_id, parked) in &targets.parked {
            let engine = try_lock_native_engine_owner(
                &parked.engine,
                BackendOperation::Contexts,
                "parked native target",
            )?;
            projected.push(project_native_target(
                &engine,
                target_id,
                parked.opener_id.clone(),
                false,
            )?);
        }
        Ok(projected)
    }

    /// Project the selected native target's complete bounded frame tree. A
    /// child frame is initialized before publication, so every returned frame
    /// has a live native document owner.
    pub async fn list_frames(&self) -> Result<Vec<FrameInfo>, BrowserBackendError> {
        self.synchronize_native_service_worker_clients().await?;
        let mut targets = self.lock_targets(BackendOperation::Contexts)?;
        if targets.active_target_id.is_none() {
            return Err(BrowserBackendError::Lifecycle {
                operation: "contexts".into(),
                state: "no-target-selected".into(),
                reason: "select an available native page target before frame discovery".into(),
            });
        }
        let mut engine = self.lock_engine_raw(BackendOperation::Contexts).await?;
        reconcile_native_frames(&mut targets.active_frames, &mut engine).await?;
        let active_frame = project_native_frame(
            &engine,
            &targets.active_frames.active_frame_id,
            targets.active_frames.active_parent_id.clone(),
            true,
        )?;
        let mut frames = vec![active_frame];
        for (frame_id, frame) in &targets.active_frames.parked {
            let frame_engine = lock_native_engine_owner(&frame.engine).await;
            frames.push(project_native_frame(
                &frame_engine,
                frame_id,
                frame.parent_id.clone(),
                false,
            )?);
        }
        Ok(order_native_frames(frames))
    }

    fn active_frame_snapshot(
        &self,
        operation: BackendOperation,
    ) -> Result<ActiveFrameSnapshot, BrowserBackendError> {
        let targets = self.lock_targets(operation)?;
        let Some(target_id) = targets.active_target_id.clone() else {
            return Ok(None);
        };
        let engine = self
            .engine
            .lock()
            .map_err(|_| poisoned_lock_error(operation, "engine"))?
            .clone();
        Ok(Some((target_id, engine, targets.active_frames.clone())))
    }

    fn validate_active_frame_snapshot(
        &self,
        operation: BackendOperation,
        target_id: &str,
        engine_owner: &Arc<tokio::sync::Mutex<NativeEngine>>,
    ) -> Result<(), BrowserBackendError> {
        let targets = self.lock_targets(operation)?;
        let current_engine = self
            .engine
            .lock()
            .map_err(|_| poisoned_lock_error(operation, "engine"))?
            .clone();
        if targets.active_target_id.as_deref() != Some(target_id)
            || !Arc::ptr_eq(&current_engine, engine_owner)
        {
            return Err(BrowserBackendError::SelectionFailed {
                reason: "active native target changed during frame projection".into(),
            });
        }
        Ok(())
    }

    async fn frame_script_bindings(
        &self,
    ) -> Result<Vec<NativeFrameScriptBinding>, BrowserBackendError> {
        let Some((target_id, engine_owner, frames)) =
            self.active_frame_snapshot(BackendOperation::Script)?
        else {
            return Ok(Vec::new());
        };
        // Dispatch synchronizes the frame tree before script preflight. Keep
        // the registry unlocked while waiting for active and child engines;
        // the async effect pump also needs that registry to route events.
        let engine = engine_owner.clone().lock_owned().await;
        let active_frame_id = frames.active_frame_id.clone();
        let parent_snapshot = engine.snapshot().map_err(native_error)?;
        let bindings = native_frame_script_children(
            &frames,
            &engine,
            &active_frame_id,
            &parent_snapshot.origin,
        )
        .await?;
        drop(engine);
        self.validate_active_frame_snapshot(BackendOperation::Script, &target_id, &engine_owner)?;
        Ok(bindings)
    }

    async fn frame_script_context(
        &self,
    ) -> Result<Option<NativeFrameScriptContext>, BrowserBackendError> {
        let Some((target_id, engine_owner, frames)) =
            self.active_frame_snapshot(BackendOperation::Script)?
        else {
            return Ok(None);
        };
        let engine = engine_owner.clone().lock_owned().await;
        let context = if let Some(parent_id) = frames.active_parent_id.clone() {
            let current_snapshot = engine.snapshot().map_err(native_error)?;
            let parent_engine = native_frame_engine(&frames, &engine, &parent_id)
                .await
                .ok_or_else(|| BrowserBackendError::SelectionFailed {
                    reason: "native frame parent disappeared during script context projection"
                        .into(),
                })?;
            let parent_snapshot = parent_engine.snapshot().map_err(native_error)?;
            let parent_same_origin = current_snapshot.origin != NativeOrigin::Opaque
                && current_snapshot.origin == parent_snapshot.origin;
            let parent_window = native_frame_script_window(
                &frames,
                &engine,
                &parent_id,
                &parent_engine,
                parent_same_origin,
            )
            .await?;
            let frame_element = frames.active_owner_node_index.and_then(|node_index| {
                parent_engine
                    .script_document_snapshot()
                    .ok()
                    .and_then(|document| {
                        document
                            .elements
                            .into_iter()
                            .find(|element| element.node_index == node_index)
                    })
            });
            drop(parent_engine);
            let top_id = native_main_frame_id(&target_id);
            let top_window = if top_id == parent_id {
                parent_window.clone()
            } else {
                let top_engine = native_frame_engine(&frames, &engine, &top_id)
                    .await
                    .ok_or_else(|| BrowserBackendError::SelectionFailed {
                        reason: "native top frame disappeared during script context projection"
                            .into(),
                    })?;
                let top_snapshot = top_engine.snapshot().map_err(native_error)?;
                let top_same_origin = current_snapshot.origin != NativeOrigin::Opaque
                    && current_snapshot.origin == top_snapshot.origin;
                native_frame_script_window(&frames, &engine, &top_id, &top_engine, top_same_origin)
                    .await?
            };
            Some(NativeFrameScriptContext {
                current_frame_id: frames.active_frame_id.clone(),
                parent: Some(parent_window),
                top: Some(top_window),
                frame_element,
            })
        } else {
            None
        };
        drop(engine);
        self.validate_active_frame_snapshot(BackendOperation::Script, &target_id, &engine_owner)?;
        Ok(context)
    }

    async fn frame_script_context_for_active_target_frame(
        &self,
        frame_id: &str,
    ) -> Result<Option<NativeFrameScriptContext>, BrowserBackendError> {
        let (target_id, engine_owner, mut frames) = {
            let targets = self.lock_targets(BackendOperation::Action)?;
            let Some(target_id) = targets.active_target_id.clone() else {
                return Ok(None);
            };
            let engine_owner = self
                .engine
                .lock()
                .map_err(|_| poisoned_lock_error(BackendOperation::Action, "engine"))?
                .clone();
            (target_id, engine_owner, targets.active_frames.clone())
        };
        let mut engine = engine_owner.clone().lock_owned().await;
        reconcile_native_frames(&mut frames, &mut engine).await?;
        let context = {
            let (parent_id, owner_node_index) = if frames.active_frame_id == frame_id {
                (
                    frames.active_parent_id.clone(),
                    frames.active_owner_node_index,
                )
            } else if let Some(frame) = frames.parked.get(frame_id) {
                (frame.parent_id.clone(), frame.owner_node_index)
            } else {
                return Ok(None);
            };
            let Some(parent_id) = parent_id else {
                return Ok(None);
            };
            let current_snapshot = {
                let current_engine = native_frame_engine(&frames, &engine, frame_id)
                    .await
                    .ok_or_else(|| BrowserBackendError::SelectionFailed {
                        reason: "native frame disappeared during action context projection".into(),
                    })?;
                current_engine.snapshot().map_err(native_error)?
            };
            let parent_engine = native_frame_engine(&frames, &engine, &parent_id)
                .await
                .ok_or_else(|| BrowserBackendError::SelectionFailed {
                    reason: "native frame parent disappeared during action context projection"
                        .into(),
                })?;
            let parent_snapshot = parent_engine.snapshot().map_err(native_error)?;
            let parent_same_origin = current_snapshot.origin != NativeOrigin::Opaque
                && current_snapshot.origin == parent_snapshot.origin;
            let parent_window = native_frame_script_window(
                &frames,
                &engine,
                &parent_id,
                &parent_engine,
                parent_same_origin,
            )
            .await?;
            let frame_element = owner_node_index.and_then(|node_index| {
                parent_engine
                    .script_document_snapshot()
                    .ok()
                    .and_then(|document| {
                        document
                            .elements
                            .into_iter()
                            .find(|element| element.node_index == node_index)
                    })
            });
            drop(parent_engine);
            let top_id = native_main_frame_id(&target_id);
            let top_window = if top_id == parent_id {
                parent_window.clone()
            } else {
                let top_engine = native_frame_engine(&frames, &engine, &top_id)
                    .await
                    .ok_or_else(|| BrowserBackendError::SelectionFailed {
                        reason: "native top frame disappeared during action context projection"
                            .into(),
                    })?;
                let top_snapshot = top_engine.snapshot().map_err(native_error)?;
                let top_same_origin = current_snapshot.origin != NativeOrigin::Opaque
                    && current_snapshot.origin == top_snapshot.origin;
                native_frame_script_window(&frames, &engine, &top_id, &top_engine, top_same_origin)
                    .await?
            };
            Some(NativeFrameScriptContext {
                current_frame_id: frame_id.to_owned(),
                parent: Some(parent_window),
                top: Some(top_window),
                frame_element,
            })
        };
        drop(engine);
        {
            let mut targets = self.lock_targets(BackendOperation::Action)?;
            let current_engine = self
                .engine
                .lock()
                .map_err(|_| poisoned_lock_error(BackendOperation::Action, "engine"))?
                .clone();
            if targets.active_target_id.as_deref() != Some(target_id.as_str())
                || !Arc::ptr_eq(&current_engine, &engine_owner)
            {
                return Err(BrowserBackendError::SelectionFailed {
                    reason: "active native target changed during action context projection".into(),
                });
            }
            targets.active_frames = frames;
        }
        Ok(context)
    }

    fn frame_route(&self, frame_id: &str) -> Result<Option<NativeFrameRoute>, BrowserBackendError> {
        validate_native_topology_id(frame_id)?;
        let targets = self.lock_targets(BackendOperation::Script)?;
        if targets.active_frames.active_frame_id == frame_id {
            return Ok(Some(NativeFrameRoute::ActiveSelected));
        }
        if targets.active_frames.parked.contains_key(frame_id) {
            return Ok(Some(NativeFrameRoute::ActiveParked));
        }
        for (target_id, target) in &targets.parked {
            if target.frames.active_frame_id == frame_id {
                return Ok(Some(NativeFrameRoute::ParkedSelected {
                    target_id: target_id.clone(),
                }));
            }
            if target.frames.parked.contains_key(frame_id) {
                return Ok(Some(NativeFrameRoute::ParkedParked {
                    target_id: target_id.clone(),
                }));
            }
        }
        Ok(None)
    }

    fn engine_owner_for_frame(
        &self,
        frame_id: &str,
        operation: BackendOperation,
    ) -> Result<Option<NativeEngineOwner>, BrowserBackendError> {
        let targets = self.lock_targets(operation)?;
        let Some(route) = native_frame_route_in_state(&targets, frame_id) else {
            return Ok(None);
        };
        let owner = match route {
            NativeFrameRoute::ActiveSelected => self
                .engine
                .lock()
                .map_err(|_| poisoned_lock_error(operation, "engine"))?
                .clone(),
            NativeFrameRoute::ActiveParked => targets
                .active_frames
                .parked
                .get(frame_id)
                .map(|frame| Arc::clone(&frame.engine))
                .ok_or_else(|| BrowserBackendError::SelectionFailed {
                    reason: "native frame disappeared while resolving its owner".into(),
                })?,
            NativeFrameRoute::ParkedSelected { target_id } => targets
                .parked
                .get(&target_id)
                .map(|target| Arc::clone(&target.engine))
                .ok_or_else(|| BrowserBackendError::SelectionFailed {
                    reason: "native target disappeared while resolving its owner".into(),
                })?,
            NativeFrameRoute::ParkedParked { target_id } => targets
                .parked
                .get(&target_id)
                .and_then(|target| target.frames.parked.get(frame_id))
                .map(|frame| Arc::clone(&frame.engine))
                .ok_or_else(|| BrowserBackendError::SelectionFailed {
                    reason: "native frame disappeared while resolving its owner".into(),
                })?,
        };
        Ok(Some(owner))
    }

    async fn service_worker_client_route(
        &self,
        client_id: &str,
    ) -> Result<Option<(NativeFrameRoute, String)>, BrowserBackendError> {
        if client_id.is_empty() {
            return Err(BrowserBackendError::InvalidConfiguration {
                field: "service worker client message target".into(),
                reason: "client id must not be empty".into(),
            });
        }
        if client_id.len() > MAX_BACKEND_ID_BYTES {
            return Err(BrowserBackendError::InvalidConfiguration {
                field: "service worker client message target".into(),
                reason: format!(
                    "client id exceeds the bounded limit ({MAX_BACKEND_ID_BYTES} bytes)"
                ),
            });
        }
        let owners = {
            let targets = self.lock_targets(BackendOperation::Script)?;
            let mut owners = Vec::new();
            if targets.active_target_id.is_some() {
                let active_owner = self
                    .engine
                    .lock()
                    .map_err(|_| poisoned_lock_error(BackendOperation::Script, "engine"))?
                    .clone();
                owners.push((
                    NativeFrameRoute::ActiveSelected,
                    targets.active_frames.active_frame_id.clone(),
                    active_owner,
                ));
                owners.extend(
                    targets
                        .active_frames
                        .parked
                        .iter()
                        .map(|(frame_id, frame)| {
                            (
                                NativeFrameRoute::ActiveParked,
                                frame_id.clone(),
                                Arc::clone(&frame.engine),
                            )
                        }),
                );
            }
            for (target_id, target) in &targets.parked {
                owners.push((
                    NativeFrameRoute::ParkedSelected {
                        target_id: target_id.clone(),
                    },
                    target.frames.active_frame_id.clone(),
                    Arc::clone(&target.engine),
                ));
                owners.extend(target.frames.parked.iter().map(|(frame_id, frame)| {
                    (
                        NativeFrameRoute::ParkedParked {
                            target_id: target_id.clone(),
                        },
                        frame_id.clone(),
                        Arc::clone(&frame.engine),
                    )
                }));
            }
            owners
        };
        for (route, frame_id, owner) in owners {
            if lock_native_engine_owner(&owner)
                .await
                .service_worker_client_id()
                == client_id
            {
                return Ok(Some((route, frame_id)));
            }
        }
        Ok(None)
    }

    fn frame_parent_id(&self, frame_id: &str) -> Result<Option<String>, BrowserBackendError> {
        validate_native_topology_id(frame_id)?;
        let targets = self.lock_targets(BackendOperation::Script)?;
        if targets.active_frames.active_frame_id == frame_id {
            return Ok(targets.active_frames.active_parent_id.clone());
        }
        if let Some(frame) = targets.active_frames.parked.get(frame_id) {
            return Ok(frame.parent_id.clone());
        }
        for target in targets.parked.values() {
            if target.frames.active_frame_id == frame_id {
                return Ok(target.frames.active_parent_id.clone());
            }
            if let Some(frame) = target.frames.parked.get(frame_id) {
                return Ok(frame.parent_id.clone());
            }
        }
        Ok(None)
    }

    fn frame_is_ancestor(
        &self,
        ancestor_id: &str,
        descendant_id: &str,
    ) -> Result<bool, BrowserBackendError> {
        validate_native_topology_id(ancestor_id)?;
        validate_native_topology_id(descendant_id)?;
        let mut current_id = descendant_id.to_owned();
        for _ in 0..NATIVE_MAX_FRAMES {
            let Some(parent_id) = self.frame_parent_id(&current_id)? else {
                return Ok(false);
            };
            if parent_id == ancestor_id {
                return Ok(true);
            }
            current_id = parent_id;
        }
        Err(BrowserBackendError::SelectionFailed {
            reason: "native frame ancestry exceeded its bounded depth".into(),
        })
    }

    async fn frame_origin(
        &self,
        frame_id: &str,
    ) -> Result<Option<NativeOrigin>, BrowserBackendError> {
        validate_native_topology_id(frame_id)?;
        let Some(owner) = self.engine_owner_for_frame(frame_id, BackendOperation::Script)? else {
            return Ok(None);
        };
        Ok(Some(
            lock_native_engine_owner(&owner)
                .await
                .snapshot()
                .map_err(native_error)?
                .origin,
        ))
    }

    async fn process_pending_frame_scripts(
        &self,
        requests: Vec<NativeFrameScriptRequest>,
    ) -> Result<(), BrowserBackendError> {
        let mut pending = VecDeque::from(requests);
        let mut processed = 0usize;
        while let Some(request) = pending.pop_front() {
            processed = processed.saturating_add(1);
            if processed > MAX_NATIVE_EFFECTS {
                return Err(BrowserBackendError::SelectionFailed {
                    reason: "native same-origin frame-script cascade exceeded its bounded limit"
                        .into(),
                });
            }
            let frame_id = request.frame_id.clone();
            let route = self.frame_route(&frame_id)?.ok_or_else(|| {
                BrowserBackendError::SelectionFailed {
                    reason: "native frame disappeared before same-origin script routing".into(),
                }
            })?;
            let source_frame_id = request.source_frame_id.clone();
            match request.command.as_ref() {
                NativeScriptCommand::AdoptNode { .. } => {
                    self.apply_frame_node_adoption(route, request).await?;
                    continue;
                }
                NativeScriptCommand::AdoptedNodeCommand { .. } => {
                    let (nested, effects, event_effects) =
                        self.apply_adopted_node_command(request).await?;
                    self.process_frame_event_effects(&source_frame_id, event_effects)
                        .await?;
                    Box::pin(self.process_pending_browser_effects((
                        effects.0, effects.1, effects.2, effects.3, effects.4, effects.5, effects.6,
                    )))
                    .await?;
                    pending.extend(nested);
                    continue;
                }
                _ => {}
            }
            let (nested, effects, event_effects) =
                self.apply_frame_script_to_frame(route, request).await?;
            self.process_frame_event_effects(&source_frame_id, event_effects)
                .await?;
            Box::pin(self.process_pending_browser_effects((
                effects.0, effects.1, effects.2, effects.3, effects.4, effects.5, effects.6,
            )))
            .await?;
            pending.extend(nested);
        }
        Ok(())
    }

    async fn apply_frame_node_adoption(
        &self,
        _destination_route: NativeFrameRoute,
        request: NativeFrameScriptRequest,
    ) -> Result<(), BrowserBackendError> {
        let NativeScriptCommand::AdoptNode {
            source_frame_id,
            destination_frame_id,
            source_generation,
            destination_generation,
            transfers,
        } = *request.command
        else {
            return Err(BrowserBackendError::InvalidConfiguration {
                field: "native node transfer command".into(),
                reason: "frame request did not contain an adoption command".into(),
            });
        };
        validate_native_topology_id(&source_frame_id)?;
        validate_native_topology_id(&destination_frame_id)?;
        validate_native_topology_id(&request.source_frame_id)?;
        if (destination_frame_id != request.frame_id && source_frame_id != request.frame_id)
            || transfers.is_empty()
        {
            return Err(BrowserBackendError::SelectionFailed {
                reason: "native node transfer target or identity map is invalid".into(),
            });
        }

        let caller_origin = self
            .frame_origin(&request.source_frame_id)
            .await?
            .ok_or_else(|| BrowserBackendError::SelectionFailed {
                reason: "native node transfer caller disappeared before routing".into(),
            })?;
        let source_origin = self.frame_origin(&source_frame_id).await?.ok_or_else(|| {
            BrowserBackendError::SelectionFailed {
                reason: "native node transfer source disappeared before routing".into(),
            }
        })?;
        let destination_origin =
            self.frame_origin(&destination_frame_id)
                .await?
                .ok_or_else(|| BrowserBackendError::SelectionFailed {
                    reason: "native node transfer destination disappeared before routing".into(),
                })?;
        if caller_origin == NativeOrigin::Opaque
            || source_origin == NativeOrigin::Opaque
            || destination_origin == NativeOrigin::Opaque
            || caller_origin != source_origin
            || source_origin != destination_origin
        {
            return Err(BrowserBackendError::UnsupportedOperation {
                operation: "same-origin frame node adoption".into(),
                reason: "cross-origin native node transfer was rejected".into(),
            });
        }

        self.transfer_native_node_between_frames(
            &request.source_frame_id,
            &source_frame_id,
            &destination_frame_id,
            source_generation,
            destination_generation,
            &transfers,
        )
        .await
    }

    async fn apply_adopted_node_command(
        &self,
        request: NativeFrameScriptRequest,
    ) -> Result<
        (
            Vec<NativeFrameScriptRequest>,
            NativeQueuedBrowserEffects,
            Vec<NativeEffect>,
        ),
        BrowserBackendError,
    > {
        let NativeScriptCommand::AdoptedNodeCommand {
            destination_frame_id,
            command,
        } = *request.command
        else {
            return Err(BrowserBackendError::InvalidConfiguration {
                field: "adopted native node command".into(),
                reason: "frame request did not contain a routed node command".into(),
            });
        };
        validate_native_topology_id(&destination_frame_id)?;
        if request.frame_id == destination_frame_id
            || matches!(
                command.as_ref(),
                NativeScriptCommand::AdoptNode { .. }
                    | NativeScriptCommand::AdoptedNodeCommand { .. }
                    | NativeScriptCommand::FrameScript { .. }
            )
        {
            return Err(BrowserBackendError::SelectionFailed {
                reason: "adopted native node relay target or command is invalid".into(),
            });
        }
        let caller_origin = self
            .frame_origin(&request.source_frame_id)
            .await?
            .ok_or_else(|| BrowserBackendError::SelectionFailed {
                reason: "adopted native node caller disappeared before routing".into(),
            })?;
        let destination_origin =
            self.frame_origin(&destination_frame_id)
                .await?
                .ok_or_else(|| BrowserBackendError::SelectionFailed {
                    reason: "adopted native node owner disappeared before routing".into(),
                })?;
        if caller_origin == NativeOrigin::Opaque || caller_origin != destination_origin {
            return Err(BrowserBackendError::UnsupportedOperation {
                operation: "adopted native node mutation".into(),
                reason: "cross-origin native node mutation was rejected".into(),
            });
        }
        {
            let targets = self.lock_targets(BackendOperation::Script)?;
            let caller_route = native_frame_route_in_state(&targets, &request.source_frame_id)
                .ok_or_else(|| BrowserBackendError::SelectionFailed {
                    reason: "adopted native node caller is no longer attached".into(),
                })?;
            let relay_route =
                native_frame_route_in_state(&targets, &request.frame_id).ok_or_else(|| {
                    BrowserBackendError::SelectionFailed {
                        reason: "adopted native node relay is no longer attached".into(),
                    }
                })?;
            let destination_route = native_frame_route_in_state(&targets, &destination_frame_id)
                .ok_or_else(|| BrowserBackendError::SelectionFailed {
                    reason: "adopted native node owner is no longer attached".into(),
                })?;
            let caller_owner = native_frame_route_owner_id(&targets, &caller_route);
            if caller_owner.is_none()
                || caller_owner != native_frame_route_owner_id(&targets, &relay_route)
                || caller_owner != native_frame_route_owner_id(&targets, &destination_route)
            {
                return Err(BrowserBackendError::UnsupportedOperation {
                    operation: "adopted native node mutation".into(),
                    reason: "owner, relay, and caller must share one browsing-context tree".into(),
                });
            }
        }
        let route = self.frame_route(&destination_frame_id)?.ok_or_else(|| {
            BrowserBackendError::SelectionFailed {
                reason: "adopted native node owner is no longer attached".into(),
            }
        })?;
        self.apply_frame_script_to_frame(
            route,
            NativeFrameScriptRequest {
                frame_id: destination_frame_id,
                source_frame_id: request.source_frame_id,
                command,
            },
        )
        .await
    }

    async fn transfer_native_node_between_frames(
        &self,
        caller_frame_id: &str,
        source_frame_id: &str,
        destination_frame_id: &str,
        source_generation: u32,
        destination_generation: u32,
        transfers: &[NativeNodeSubtreeTransfer],
    ) -> Result<(), BrowserBackendError> {
        let mut targets = self.lock_targets(BackendOperation::Script)?;
        let caller_route =
            native_frame_route_in_state(&targets, caller_frame_id).ok_or_else(|| {
                BrowserBackendError::SelectionFailed {
                    reason: "native node transfer caller frame is no longer attached".into(),
                }
            })?;
        let source_route =
            native_frame_route_in_state(&targets, source_frame_id).ok_or_else(|| {
                BrowserBackendError::SelectionFailed {
                    reason: "native node transfer source frame is no longer attached".into(),
                }
            })?;
        let destination_route = native_frame_route_in_state(&targets, destination_frame_id)
            .ok_or_else(|| BrowserBackendError::SelectionFailed {
                reason: "native node transfer destination frame is no longer attached".into(),
            })?;
        let caller_owner = native_frame_route_owner_id(&targets, &caller_route);
        let source_owner = native_frame_route_owner_id(&targets, &source_route);
        let destination_owner = native_frame_route_owner_id(&targets, &destination_route);
        if caller_owner.is_none()
            || caller_owner != source_owner
            || source_owner != destination_owner
            || source_frame_id == destination_frame_id
        {
            return Err(BrowserBackendError::UnsupportedOperation {
                operation: "same-tree native node adoption".into(),
                reason: "native node transfer requires live owners in one top-level browsing tree"
                    .into(),
            });
        }

        match (&source_route, &destination_route) {
            (NativeFrameRoute::ActiveSelected, NativeFrameRoute::ActiveParked)
            | (NativeFrameRoute::ActiveParked, NativeFrameRoute::ActiveSelected) => {
                let source_is_root = matches!(&source_route, NativeFrameRoute::ActiveSelected);
                let parked_frame_id = if source_is_root {
                    destination_frame_id
                } else {
                    source_frame_id
                };
                let mut engine = self.lock_engine_raw(BackendOperation::Script).await?;
                let frame = targets
                    .active_frames
                    .parked
                    .remove(parked_frame_id)
                    .ok_or_else(|| BrowserBackendError::SelectionFailed {
                        reason: "native transfer frame disappeared while locking its owner".into(),
                    })?;
                let mut frame_engine = lock_native_engine_owner(&frame.engine).await;
                let result = if source_is_root {
                    coordinate_native_document_adoption(
                        &mut engine,
                        &mut frame_engine,
                        source_frame_id,
                        destination_frame_id,
                        source_generation,
                        destination_generation,
                        transfers,
                    )
                    .await
                } else {
                    coordinate_native_document_adoption(
                        &mut frame_engine,
                        &mut engine,
                        source_frame_id,
                        destination_frame_id,
                        source_generation,
                        destination_generation,
                        transfers,
                    )
                    .await
                };
                targets
                    .active_frames
                    .parked
                    .insert(parked_frame_id.to_owned(), frame);
                result
            }
            (NativeFrameRoute::ActiveParked, NativeFrameRoute::ActiveParked) => {
                let source_frame = targets
                    .active_frames
                    .parked
                    .remove(source_frame_id)
                    .ok_or_else(|| BrowserBackendError::SelectionFailed {
                        reason: "native transfer source frame disappeared while locking its owner"
                            .into(),
                    })?;
                let Some(destination_frame) =
                    targets.active_frames.parked.remove(destination_frame_id)
                else {
                    targets
                        .active_frames
                        .parked
                        .insert(source_frame_id.to_owned(), source_frame);
                    return Err(BrowserBackendError::SelectionFailed {
                        reason:
                            "native transfer destination frame disappeared while locking its owner"
                                .into(),
                    });
                };
                let (mut source_engine, mut destination_engine) = tokio::join!(
                    lock_native_engine_owner(&source_frame.engine),
                    lock_native_engine_owner(&destination_frame.engine),
                );
                let result = coordinate_native_document_adoption(
                    &mut source_engine,
                    &mut destination_engine,
                    source_frame_id,
                    destination_frame_id,
                    source_generation,
                    destination_generation,
                    transfers,
                )
                .await;
                targets
                    .active_frames
                    .parked
                    .insert(source_frame_id.to_owned(), source_frame);
                targets
                    .active_frames
                    .parked
                    .insert(destination_frame_id.to_owned(), destination_frame);
                result
            }
            (
                NativeFrameRoute::ParkedSelected {
                    target_id: source_target,
                },
                NativeFrameRoute::ParkedParked {
                    target_id: destination_target,
                },
            ) if source_target == destination_target => {
                let target = targets.parked.get_mut(source_target).ok_or_else(|| {
                    BrowserBackendError::SelectionFailed {
                        reason: "native transfer top-level target disappeared".into(),
                    }
                })?;
                let frame = target
                    .frames
                    .parked
                    .remove(destination_frame_id)
                    .ok_or_else(|| BrowserBackendError::SelectionFailed {
                        reason: "native transfer child frame disappeared while locking its owner"
                            .into(),
                    })?;
                let mut target_engine = lock_native_engine_owner(&target.engine).await;
                let mut frame_engine = lock_native_engine_owner(&frame.engine).await;
                let result = coordinate_native_document_adoption(
                    &mut target_engine,
                    &mut frame_engine,
                    source_frame_id,
                    destination_frame_id,
                    source_generation,
                    destination_generation,
                    transfers,
                )
                .await;
                target
                    .frames
                    .parked
                    .insert(destination_frame_id.to_owned(), frame);
                result
            }
            (
                NativeFrameRoute::ParkedParked {
                    target_id: source_target,
                },
                NativeFrameRoute::ParkedSelected {
                    target_id: destination_target,
                },
            ) if source_target == destination_target => {
                let target = targets.parked.get_mut(source_target).ok_or_else(|| {
                    BrowserBackendError::SelectionFailed {
                        reason: "native transfer top-level target disappeared".into(),
                    }
                })?;
                let frame = target
                    .frames
                    .parked
                    .remove(source_frame_id)
                    .ok_or_else(|| BrowserBackendError::SelectionFailed {
                        reason: "native transfer source frame disappeared while locking its owner"
                            .into(),
                    })?;
                let mut target_engine = lock_native_engine_owner(&target.engine).await;
                let mut frame_engine = lock_native_engine_owner(&frame.engine).await;
                let result = coordinate_native_document_adoption(
                    &mut frame_engine,
                    &mut target_engine,
                    source_frame_id,
                    destination_frame_id,
                    source_generation,
                    destination_generation,
                    transfers,
                )
                .await;
                target
                    .frames
                    .parked
                    .insert(source_frame_id.to_owned(), frame);
                result
            }
            (
                NativeFrameRoute::ParkedParked {
                    target_id: source_target,
                },
                NativeFrameRoute::ParkedParked {
                    target_id: destination_target,
                },
            ) if source_target == destination_target => {
                let target = targets.parked.get_mut(source_target).ok_or_else(|| {
                    BrowserBackendError::SelectionFailed {
                        reason: "native transfer top-level target disappeared".into(),
                    }
                })?;
                let source_frame =
                    target
                        .frames
                        .parked
                        .remove(source_frame_id)
                        .ok_or_else(|| BrowserBackendError::SelectionFailed {
                            reason:
                                "native transfer source frame disappeared while locking its owner"
                                    .into(),
                        })?;
                let Some(destination_frame) = target.frames.parked.remove(destination_frame_id)
                else {
                    target
                        .frames
                        .parked
                        .insert(source_frame_id.to_owned(), source_frame);
                    return Err(BrowserBackendError::SelectionFailed {
                        reason:
                            "native transfer destination frame disappeared while locking its owner"
                                .into(),
                    });
                };
                let (mut source_engine, mut destination_engine) = tokio::join!(
                    lock_native_engine_owner(&source_frame.engine),
                    lock_native_engine_owner(&destination_frame.engine),
                );
                let result = coordinate_native_document_adoption(
                    &mut source_engine,
                    &mut destination_engine,
                    source_frame_id,
                    destination_frame_id,
                    source_generation,
                    destination_generation,
                    transfers,
                )
                .await;
                target
                    .frames
                    .parked
                    .insert(source_frame_id.to_owned(), source_frame);
                target
                    .frames
                    .parked
                    .insert(destination_frame_id.to_owned(), destination_frame);
                result
            }
            _ => Err(BrowserBackendError::UnsupportedOperation {
                operation: "same-tree native node adoption".into(),
                reason:
                    "native node transfer topology is unsupported or belongs to independent roots"
                        .into(),
            }),
        }
    }

    async fn apply_frame_script_to_frame(
        &self,
        route: NativeFrameRoute,
        request: NativeFrameScriptRequest,
    ) -> Result<
        (
            Vec<NativeFrameScriptRequest>,
            NativeQueuedBrowserEffects,
            Vec<NativeEffect>,
        ),
        BrowserBackendError,
    > {
        let source_origin = self
            .frame_origin(&request.source_frame_id)
            .await?
            .ok_or_else(|| BrowserBackendError::SelectionFailed {
                reason: "native frame script source disappeared before routing".into(),
            })?;
        let target_origin = self.frame_origin(&request.frame_id).await?.ok_or_else(|| {
            BrowserBackendError::SelectionFailed {
                reason: "native frame script target disappeared before routing".into(),
            }
        })?;
        if source_origin == NativeOrigin::Opaque || source_origin != target_origin {
            return Err(BrowserBackendError::UnsupportedOperation {
                operation: "same-origin frame script".into(),
                reason: "cross-origin frame DOM access was rejected".into(),
            });
        }

        let target_frame_id = request.frame_id.clone();
        let NativeFrameScriptRequest { command, .. } = request;
        let suppress_parent_events = parent_projected_event_kinds(&command);
        let (nested, effects, event_effects, owner_id, window_name) = match route {
            NativeFrameRoute::ActiveSelected => {
                let mut engine = self.lock_engine_raw(BackendOperation::Script).await?;
                let event_effects = engine
                    .apply_frame_script_command_with_effects_async(*command)
                    .await
                    .map_err(native_error)?;
                let nested = engine.take_pending_frame_scripts();
                let (effects, window_name) = take_native_browser_effects(&mut engine)?;
                let owner_id = engine.config().context_id.clone();
                (nested, effects, event_effects, owner_id, window_name)
            }
            NativeFrameRoute::ActiveParked => {
                let (frame_owner, owner_id) = {
                    let targets = self.lock_targets(BackendOperation::Script)?;
                    let frame = targets
                        .active_frames
                        .parked
                        .get(&target_frame_id)
                        .ok_or_else(|| BrowserBackendError::SelectionFailed {
                            reason: "native frame disappeared before same-origin script routing"
                                .into(),
                        })?;
                    let owner_id = targets.active_target_id.clone().ok_or_else(|| {
                        BrowserBackendError::SelectionFailed {
                            reason: "native frame owner target disappeared during script routing"
                                .into(),
                        }
                    })?;
                    (Arc::clone(&frame.engine), owner_id)
                };
                let mut frame_engine = lock_native_engine_owner(&frame_owner).await;
                let result = frame_engine
                    .apply_frame_script_command_with_effects_async(*command)
                    .await
                    .map_err(native_error);
                let nested = frame_engine.take_pending_frame_scripts();
                let event_effects = result?;
                let (effects, window_name) = take_native_browser_effects(&mut frame_engine)?;
                (nested, effects, event_effects, owner_id, window_name)
            }
            NativeFrameRoute::ParkedSelected { target_id } => {
                let target_owner = {
                    let targets = self.lock_targets(BackendOperation::Script)?;
                    let target = targets.parked.get(&target_id).ok_or_else(|| {
                        BrowserBackendError::SelectionFailed {
                            reason: "native frame owner target disappeared during script routing"
                                .into(),
                        }
                    })?;
                    Arc::clone(&target.engine)
                };
                let mut target_engine = lock_native_engine_owner(&target_owner).await;
                let event_effects = target_engine
                    .apply_frame_script_command_with_effects_async(*command)
                    .await
                    .map_err(native_error)?;
                let nested = target_engine.take_pending_frame_scripts();
                let (effects, window_name) = take_native_browser_effects(&mut target_engine)?;
                (nested, effects, event_effects, target_id, window_name)
            }
            NativeFrameRoute::ParkedParked { target_id } => {
                let frame_owner = {
                    let targets = self.lock_targets(BackendOperation::Script)?;
                    let target = targets.parked.get(&target_id).ok_or_else(|| {
                        BrowserBackendError::SelectionFailed {
                            reason: "native frame owner target disappeared during script routing"
                                .into(),
                        }
                    })?;
                    let frame = target.frames.parked.get(&target_frame_id).ok_or_else(|| {
                        BrowserBackendError::SelectionFailed {
                            reason: "native frame disappeared before same-origin script routing"
                                .into(),
                        }
                    })?;
                    Arc::clone(&frame.engine)
                };
                let mut frame_engine = lock_native_engine_owner(&frame_owner).await;
                let event_effects = frame_engine
                    .apply_frame_script_command_with_effects_async(*command)
                    .await
                    .map_err(native_error)?;
                let nested = frame_engine.take_pending_frame_scripts();
                let (effects, window_name) = take_native_browser_effects(&mut frame_engine)?;
                (nested, effects, event_effects, target_id, window_name)
            }
        };
        self.sync_target_name(&owner_id, &window_name)?;
        let event_effects = event_effects
            .into_iter()
            .filter(|effect| !suppress_parent_events.contains(&effect.kind))
            .collect();
        Ok((nested, effects, event_effects))
    }

    async fn dispatch_frame_events_to_parent(
        &self,
        parent_id: &str,
        child_id: &str,
        effects: &[NativeEffect],
    ) -> Result<
        (
            Vec<NativeFrameScriptRequest>,
            NativeQueuedBrowserEffects,
            Vec<NativeEffect>,
        ),
        BrowserBackendError,
    > {
        let empty = NativeQueuedBrowserEffects::default;
        if effects.is_empty() || !self.frame_is_ancestor(parent_id, child_id)? {
            return Ok((Vec::new(), empty(), Vec::new()));
        }
        let Some(source_origin) = self.frame_origin(child_id).await? else {
            return Ok((Vec::new(), empty(), Vec::new()));
        };
        let Some(parent_origin) = self.frame_origin(parent_id).await? else {
            return Ok((Vec::new(), empty(), Vec::new()));
        };
        if source_origin == NativeOrigin::Opaque || source_origin != parent_origin {
            return Ok((Vec::new(), empty(), Vec::new()));
        }
        let route =
            self.frame_route(parent_id)?
                .ok_or_else(|| BrowserBackendError::SelectionFailed {
                    reason: "native frame parent disappeared before event projection".into(),
                })?;
        self.dispatch_frame_events_to_parent_route(route, parent_id, child_id, effects)
            .await
    }

    async fn dispatch_frame_events_to_parent_route(
        &self,
        route: NativeFrameRoute,
        parent_id: &str,
        child_id: &str,
        effects: &[NativeEffect],
    ) -> Result<
        (
            Vec<NativeFrameScriptRequest>,
            NativeQueuedBrowserEffects,
            Vec<NativeEffect>,
        ),
        BrowserBackendError,
    > {
        let child_frame_id = child_id.to_owned();
        let (nested, queued, propagated, owner_id, window_name) = match route {
            NativeFrameRoute::ActiveSelected => {
                let (frames, owner_id) = {
                    let targets = self.lock_targets(BackendOperation::Script)?;
                    let owner_id = targets.active_target_id.clone().ok_or_else(|| {
                        BrowserBackendError::SelectionFailed {
                            reason: "native frame owner target disappeared during event projection"
                                .into(),
                        }
                    })?;
                    (targets.active_frames.clone(), owner_id)
                };
                let mut engine = self.lock_engine_raw(BackendOperation::Script).await?;
                let parent_origin = engine.snapshot().map_err(native_error)?.origin;
                let bindings =
                    native_frame_script_children(&frames, &engine, parent_id, &parent_origin)
                        .await?;
                engine.set_frame_script_bindings(bindings);
                let (nested, queued, propagated) =
                    dispatch_frame_events_to_parent_engine(&mut engine, &child_frame_id, effects)
                        .await?;
                let window_name = engine.config().window_name.clone();
                (nested, queued, propagated, owner_id, window_name)
            }
            NativeFrameRoute::ActiveParked => {
                let (frames, parent_owner, owner_id) = {
                    let targets = self.lock_targets(BackendOperation::Script)?;
                    let parent_owner = Arc::clone(
                        &targets
                            .active_frames
                            .parked
                            .get(parent_id)
                            .ok_or_else(|| BrowserBackendError::SelectionFailed {
                                reason: "native frame parent disappeared before event projection"
                                    .into(),
                            })?
                            .engine,
                    );
                    let owner_id = targets.active_target_id.clone().ok_or_else(|| {
                        BrowserBackendError::SelectionFailed {
                            reason: "native frame owner target disappeared during event projection"
                                .into(),
                        }
                    })?;
                    (targets.active_frames.clone(), parent_owner, owner_id)
                };
                let active_engine = self.lock_engine_raw(BackendOperation::Script).await?;
                let mut parent_engine = lock_native_engine_owner(&parent_owner).await;
                let parent_origin = parent_engine.snapshot().map_err(native_error)?.origin;
                let bindings = native_frame_script_children(
                    &frames,
                    &active_engine,
                    parent_id,
                    &parent_origin,
                )
                .await?;
                parent_engine.set_frame_script_bindings(bindings);
                let (nested, queued, propagated) = dispatch_frame_events_to_parent_engine(
                    &mut parent_engine,
                    &child_frame_id,
                    effects,
                )
                .await?;
                let window_name = parent_engine.config().window_name.clone();
                (nested, queued, propagated, owner_id, window_name)
            }
            NativeFrameRoute::ParkedSelected { target_id } => {
                let (frames, target_owner) = {
                    let targets = self.lock_targets(BackendOperation::Script)?;
                    let target = targets.parked.get(&target_id).ok_or_else(|| {
                        BrowserBackendError::SelectionFailed {
                            reason: "native frame owner target disappeared during event projection"
                                .into(),
                        }
                    })?;
                    (target.frames.clone(), Arc::clone(&target.engine))
                };
                let mut target_engine = lock_native_engine_owner(&target_owner).await;
                let parent_origin = target_engine.snapshot().map_err(native_error)?.origin;
                let bindings = native_frame_script_children(
                    &frames,
                    &target_engine,
                    parent_id,
                    &parent_origin,
                )
                .await?;
                target_engine.set_frame_script_bindings(bindings);
                let (nested, queued, propagated) = dispatch_frame_events_to_parent_engine(
                    &mut target_engine,
                    &child_frame_id,
                    effects,
                )
                .await?;
                let window_name = target_engine.config().window_name.clone();
                (nested, queued, propagated, target_id, window_name)
            }
            NativeFrameRoute::ParkedParked { target_id } => {
                let (frames, active_owner, parent_owner) = {
                    let targets = self.lock_targets(BackendOperation::Script)?;
                    let target = targets.parked.get(&target_id).ok_or_else(|| {
                        BrowserBackendError::SelectionFailed {
                            reason: "native frame owner target disappeared during event projection"
                                .into(),
                        }
                    })?;
                    let parent_owner = Arc::clone(
                        &target
                            .frames
                            .parked
                            .get(parent_id)
                            .ok_or_else(|| BrowserBackendError::SelectionFailed {
                                reason: "native frame parent disappeared before event projection"
                                    .into(),
                            })?
                            .engine,
                    );
                    (
                        target.frames.clone(),
                        Arc::clone(&target.engine),
                        parent_owner,
                    )
                };
                let target_engine = lock_native_engine_owner(&active_owner).await;
                let mut parent_engine = lock_native_engine_owner(&parent_owner).await;
                let parent_origin = parent_engine.snapshot().map_err(native_error)?.origin;
                let bindings = native_frame_script_children(
                    &frames,
                    &target_engine,
                    parent_id,
                    &parent_origin,
                )
                .await?;
                parent_engine.set_frame_script_bindings(bindings);
                let (nested, queued, propagated) = dispatch_frame_events_to_parent_engine(
                    &mut parent_engine,
                    &child_frame_id,
                    effects,
                )
                .await?;
                let window_name = parent_engine.config().window_name.clone();
                (nested, queued, propagated, target_id, window_name)
            }
        };
        self.sync_target_name(&owner_id, &window_name)?;
        Ok((nested, queued, propagated))
    }

    async fn process_frame_event_effects(
        &self,
        source_frame_id: &str,
        effects: Vec<NativeEffect>,
    ) -> Result<(), BrowserBackendError> {
        let Some(first_parent_id) = self.frame_parent_id(source_frame_id)? else {
            return Ok(());
        };
        let mut pending_events =
            VecDeque::from([(source_frame_id.to_owned(), first_parent_id, effects, true)]);
        let mut processed = 0usize;
        let mut pending_scripts = Vec::new();
        let mut pending_browser = Vec::new();
        while let Some((source_id, parent_id, effects, forward_original)) =
            pending_events.pop_front()
        {
            if effects.is_empty() {
                continue;
            }
            processed = processed.saturating_add(1);
            if processed > MAX_NATIVE_EFFECTS.saturating_mul(NATIVE_MAX_FRAMES) {
                return Err(BrowserBackendError::SelectionFailed {
                    reason: "native frame event propagation exceeded its bounded work limit".into(),
                });
            }
            let (nested, queued, parent_effects) = self
                .dispatch_frame_events_to_parent(&parent_id, &source_id, &effects)
                .await?;
            pending_scripts.extend(nested);
            pending_browser.push(queued);
            if let Some(next_parent_id) = self.frame_parent_id(&parent_id)? {
                if !parent_effects.is_empty() {
                    pending_events.push_front((
                        parent_id.clone(),
                        next_parent_id.clone(),
                        parent_effects,
                        false,
                    ));
                }
                if forward_original {
                    pending_events.push_back((source_id, next_parent_id, effects, true));
                }
            }
        }
        Box::pin(self.process_pending_frame_scripts(pending_scripts)).await?;
        for queued in pending_browser {
            Box::pin(self.process_pending_browser_effects((
                queued.0, queued.1, queued.2, queued.3, queued.4, queued.5, queued.6,
            )))
            .await?;
        }
        Ok(())
    }

    async fn process_native_frame_lifecycle_effects(
        &self,
        owner_id: &str,
        effects: Vec<NativeFrameLifecycleEffects>,
    ) -> Result<NativeQueuedBrowserEffects, BrowserBackendError> {
        let mut browser = NativeQueuedBrowserEffects::default();
        for effect in effects {
            self.sync_target_name(owner_id, &effect.runtime.window_name)?;
            self.process_frame_event_effects(&effect.frame_id, effect.runtime.events)
                .await?;
            Box::pin(self.process_pending_frame_scripts(effect.runtime.frame_scripts)).await?;
            append_native_queued_browser_effects(&mut browser, effect.runtime.browser);
        }
        Ok(browser)
    }

    async fn process_selected_frame_events(
        &self,
        frame_id: &str,
        effects: Vec<NativeEffect>,
    ) -> Result<(), BrowserBackendError> {
        self.process_frame_event_effects(frame_id, effects).await
    }

    pub fn active_frame_id(&self) -> Result<String, BrowserBackendError> {
        let targets = self.lock_targets(BackendOperation::Contexts)?;
        if targets.active_target_id.is_none() {
            return Err(BrowserBackendError::Lifecycle {
                operation: "contexts".into(),
                state: "no-target-selected".into(),
                reason: "select an available native page target before frame discovery".into(),
            });
        }
        Ok(targets.active_frames.active_frame_id.clone())
    }

    pub async fn select_target(
        &self,
        target_id: &str,
    ) -> Result<PageTargetInfo, BrowserBackendError> {
        validate_native_topology_id(target_id)?;
        let mut targets = self.lock_targets(BackendOperation::Contexts)?;
        if targets.active_target_id.as_deref() == Some(target_id) {
            let engine = self.lock_engine_raw(BackendOperation::Contexts).await?;
            return project_native_target(
                &engine,
                target_id,
                targets.active_opener_id.clone(),
                true,
            );
        }

        let Some(parked) = targets.parked.remove(target_id) else {
            return Err(BrowserBackendError::SelectionFailed {
                reason: "native page target was not found; call listTargets to refresh topology"
                    .into(),
            });
        };
        let parked_engine = parked.engine.clone();
        let parked_engine_guard = lock_native_engine_owner(&parked_engine).await;
        if let Err(error) = parked_engine_guard.context() {
            targets.parked.insert(target_id.to_owned(), parked);
            return Err(native_error(error));
        }
        drop(parked_engine_guard);
        let NativeParkedTarget {
            engine: parked_engine,
            opener_id,
            frames: parked_frames,
            name,
        } = parked;
        let old_engine = {
            let mut active_engine = self
                .engine
                .lock()
                .map_err(|_| poisoned_lock_error(BackendOperation::Contexts, "engine"))?;
            std::mem::replace(&mut *active_engine, parked_engine)
        };
        let old_frames = std::mem::replace(&mut targets.active_frames, parked_frames);
        let old_target_id = targets.active_target_id.replace(target_id.to_owned());
        let old_opener_id = std::mem::replace(&mut targets.active_opener_id, opener_id);
        let old_name = std::mem::replace(&mut targets.active_name, name);
        if let Some(old_target_id) = old_target_id {
            targets.parked.insert(
                old_target_id,
                NativeParkedTarget {
                    engine: old_engine,
                    opener_id: old_opener_id,
                    frames: old_frames,
                    name: old_name,
                },
            );
        }
        let active_engine = self.lock_engine_raw(BackendOperation::Contexts).await?;
        project_native_target(
            &active_engine,
            target_id,
            targets.active_opener_id.clone(),
            true,
        )
    }

    /// Create and initialize a new independent native page target. The new
    /// target is intentionally not selected, matching the public target API.
    pub async fn create_target(&self, url: &str) -> Result<PageTargetInfo, BrowserBackendError> {
        let navigation = NativeNavigationRequest::get(url);
        let (
            target,
            popups,
            messages,
            closes,
            navigations,
            service_worker_open_windows,
            service_worker_client_messages,
            worker_coordinator_effects,
        ) = self.create_target_named(&navigation, None, None).await?;
        self.process_pending_browser_effects((
            popups,
            messages,
            closes,
            navigations,
            service_worker_open_windows,
            service_worker_client_messages,
            worker_coordinator_effects,
        ))
        .await?;
        Ok(target)
    }

    async fn create_target_named(
        &self,
        navigation: &NativeNavigationRequest,
        name: Option<String>,
        opener_id: Option<String>,
    ) -> Result<
        (
            PageTargetInfo,
            Vec<NativePopupRequest>,
            Vec<NativePostMessageRequest>,
            Vec<NativeWindowCloseRequest>,
            Vec<NativeWindowNavigationRequest>,
            Vec<NativeServiceWorkerOpenWindowRequest>,
            Vec<NativeServiceWorkerClientMessage>,
            Vec<NativeWorkerCoordinatorEffect>,
        ),
        BrowserBackendError,
    > {
        if let Some(name) = name.as_deref() {
            validate_native_popup_name(name)?;
        }
        let active_owner = self
            .engine
            .lock()
            .map_err(|_| poisoned_lock_error(BackendOperation::Contexts, "engine"))?
            .clone();
        let (base_config, active_url, shared_cookie_jar) = {
            let engine = lock_native_engine_owner(&active_owner).await;
            (
                engine.config().clone(),
                engine.context().map_err(native_error)?.url,
                engine.shared_cookie_jar(),
            )
        };
        let (target_id, opener_id, opener_window_name, opener_is_active, opener_owner) = {
            let mut targets = self.lock_targets(BackendOperation::Contexts)?;
            if targets.target_count() >= NATIVE_MAX_TARGETS {
                return Err(BrowserBackendError::SelectionFailed {
                    reason: format!("native target limit reached ({NATIVE_MAX_TARGETS})"),
                });
            }
            let target_id = targets.next_target_id();
            let opener_id = opener_id.or_else(|| targets.active_target_id.clone());
            let opener_window_name = opener_id
                .as_deref()
                .and_then(|opener_id| {
                    if targets.active_target_id.as_deref() == Some(opener_id) {
                        targets.active_name.clone()
                    } else {
                        targets
                            .parked
                            .get(opener_id)
                            .and_then(|target| target.name.clone())
                    }
                })
                .unwrap_or_default();
            let opener_is_active = opener_id
                .as_deref()
                .is_some_and(|id| targets.active_target_id.as_deref() == Some(id));
            let opener_owner = opener_id.as_deref().and_then(|id| {
                targets
                    .parked
                    .get(id)
                    .map(|target| Arc::clone(&target.engine))
            });
            (
                target_id,
                opener_id,
                opener_window_name,
                opener_is_active,
                opener_owner,
            )
        };
        let opener_url = if opener_is_active {
            active_url
        } else if let Some(owner) = opener_owner {
            lock_native_engine_owner(&owner)
                .await
                .context()
                .map_err(native_error)?
                .url
        } else {
            String::new()
        };
        let initial_window_name = name.clone().unwrap_or_default();
        let initial_url = if navigation.method == NativeNavigationMethod::Post
            || navigation.object_url.is_some()
        {
            "about:blank"
        } else {
            navigation.url.as_str()
        };
        let config = base_config
            .with_context_id(target_id.clone())
            .with_opener_window_name(opener_window_name)
            .with_opener_url(opener_url)
            .with_window_name(initial_window_name)
            .with_initial_url(initial_url.to_owned());
        let config = if let Some(opener_id) = opener_id.as_deref() {
            config.with_opener_context_id(opener_id.to_owned())
        } else {
            config
        };
        let dialog_control = self.dialog_control.clone();
        let content_process_event_notify = Arc::clone(&self.content_process_event_notify);
        let navigation = navigation.clone();
        let task_target_id = target_id.clone();
        let task_opener_id = opener_id.clone();
        let (
            mut engine,
            target,
            target_name,
            nested,
            nested_messages,
            nested_window_closes,
            nested_window_navigations,
            nested_service_worker_open_windows,
            nested_service_worker_client_messages,
            nested_page_message_port_commands,
        ) = tokio::spawn(async move {
            let mut engine = NativeEngine::new_with_browser_shared_workers_and_cookie_jar(
                config,
                dialog_control,
                shared_cookie_jar,
            )
            .map_err(native_error)?;
            engine.set_content_process_event_notify(content_process_event_notify);
            if let Err(error) = engine.initialize_async().await {
                let _ = engine.close_async().await;
                return Err(native_error(error));
            }
            if (navigation.method == NativeNavigationMethod::Post
                || navigation.object_url.is_some())
                && let Err(error) = engine.navigate_request_async(navigation, 0).await
            {
                let _ = engine.close_async().await;
                return Err(native_error(error));
            }
            let nested = engine.take_pending_popups();
            let nested_messages = engine.take_pending_post_messages();
            let nested_window_closes = engine.take_pending_window_closes();
            let nested_window_navigations = engine.take_pending_window_navigations();
            let nested_service_worker_open_windows =
                engine.take_pending_service_worker_open_windows();
            let nested_service_worker_client_messages =
                engine.take_pending_service_worker_client_messages();
            let nested_page_message_port_commands =
                take_native_worker_coordinator_effects(&mut engine).map_err(native_error)?;
            let target_name = native_window_name(&engine.config().window_name);
            let target = match project_native_target(
                &engine,
                &task_target_id,
                task_opener_id.clone(),
                false,
            ) {
                Ok(target) => target,
                Err(error) => {
                    let _ = engine.close_async().await;
                    return Err(error);
                }
            };
            Ok::<_, BrowserBackendError>((
                engine,
                target,
                target_name,
                nested,
                nested_messages,
                nested_window_closes,
                nested_window_navigations,
                nested_service_worker_open_windows,
                nested_service_worker_client_messages,
                nested_page_message_port_commands,
            ))
        })
        .await
        .map_err(|_| BrowserBackendError::Lifecycle {
            operation: "create native page target".into(),
            state: "initialization-task-failed".into(),
            reason: "target initialization task terminated before returning".into(),
        })??;
        let mut targets = self.lock_targets(BackendOperation::Contexts)?;
        if targets.target_count() >= NATIVE_MAX_TARGETS || targets.parked.contains_key(&target_id) {
            let _ = engine.close_async().await;
            return Err(BrowserBackendError::SelectionFailed {
                reason: format!("native target limit reached ({NATIVE_MAX_TARGETS})"),
            });
        }
        targets.parked.insert(
            target_id.clone(),
            NativeParkedTarget {
                engine: Arc::new(tokio::sync::Mutex::new(engine)),
                opener_id,
                frames: NativeFrameState::new(&target_id),
                name: target_name,
            },
        );
        Ok((
            target,
            nested,
            nested_messages,
            nested_window_closes,
            nested_window_navigations,
            nested_service_worker_open_windows,
            nested_service_worker_client_messages,
            nested_page_message_port_commands,
        ))
    }

    /// Click a native target and require the action to create exactly one
    /// causally-owned page target. The returned popup remains parked and the
    /// opener remains selected, matching the shared popup contract.
    pub async fn click_expect_popup(
        &self,
        target: &str,
    ) -> Result<(ActionResult, PageTargetInfo), BrowserBackendError> {
        let preflight = self
            .preflight_target(target, NativePreflightAction::Click)
            .await?;
        self.click_expect_popup_in_frame(target, preflight.frame_id.as_deref())
            .await
    }

    /// Click one exact frame-local target and require exactly one popup. The
    /// frame ID normally comes from the same fresh preflight used by the
    /// caller, so a child-frame target cannot be accidentally sent to the
    /// active root document.
    pub async fn click_expect_popup_in_frame(
        &self,
        target: &str,
        frame_id: Option<&str>,
    ) -> Result<(ActionResult, PageTargetInfo), BrowserBackendError> {
        let frame_id = frame_id.ok_or_else(|| BrowserBackendError::UnsupportedOperation {
            operation: "clickExpectPopup".into(),
            reason: "popup click target did not resolve to one native frame".into(),
        })?;
        let route =
            self.frame_route(frame_id)?
                .ok_or_else(|| BrowserBackendError::SelectionFailed {
                    reason: "native popup click frame disappeared before dispatch".into(),
                })?;
        let proxy_updates = self.window_proxy_updates(frame_id).await?;
        let (revision, accepted, runtime_effects, owner_id) = self
            .apply_action_to_native_frame(
                route,
                frame_id,
                NativeAction::Click {
                    target: target.to_owned(),
                },
                &proxy_updates,
            )
            .await?;
        let popup_count = runtime_effects.browser.0.len();
        if popup_count != 1 {
            return Err(BrowserBackendError::UnsupportedOperation {
                operation: "clickExpectPopup".into(),
                reason: if popup_count == 0 {
                    "click did not create a new native page target".into()
                } else {
                    format!(
                        "click created {popup_count} native page targets; exactly one is required"
                    )
                },
            });
        }
        self.sync_target_name(&owner_id, &runtime_effects.window_name)?;
        if accepted {
            self.set_active_frame_focus(frame_id)?;
        }
        self.process_selected_frame_events(frame_id, runtime_effects.events)
            .await?;
        self.process_pending_frame_scripts(runtime_effects.frame_scripts)
            .await?;
        let mut created = self
            .process_pending_browser_effects((
                runtime_effects.browser.0,
                runtime_effects.browser.1,
                runtime_effects.browser.2,
                runtime_effects.browser.3,
                runtime_effects.browser.4,
                runtime_effects.browser.5,
                runtime_effects.browser.6,
            ))
            .await?;
        let popup = created
            .pop()
            .expect("popup URL count was validated before materialization");
        Ok((
            ActionResult {
                context_id: owner_id,
                revision,
                accepted,
            },
            popup,
        ))
    }

    async fn process_pending_browser_effects(
        &self,
        effects: NativeQueuedBrowserEffects,
    ) -> Result<Vec<PageTargetInfo>, BrowserBackendError> {
        let (
            popup_requests,
            post_messages,
            window_closes,
            window_navigations,
            service_worker_open_window_requests,
            service_worker_client_messages,
            worker_coordinator_effects,
        ) = effects;
        let mut pending_popups = VecDeque::from(popup_requests);
        let mut pending_messages = VecDeque::from(post_messages);
        let mut pending_window_closes = VecDeque::from(window_closes);
        let mut pending_window_navigations = VecDeque::from(window_navigations);
        let mut pending_service_worker_open_windows =
            VecDeque::from(service_worker_open_window_requests);
        let mut pending_service_worker_client_messages =
            VecDeque::from(service_worker_client_messages);
        let mut pending_worker_coordinator_effects = VecDeque::from(worker_coordinator_effects);
        let mut created: Vec<PageTargetInfo> = Vec::new();
        let mut next_source = *self
            .browser_effect_cursor
            .lock()
            .map_err(|_| poisoned_lock_error(BackendOperation::Effects, "browser effect"))?;
        let mut processed = 0usize;
        while !pending_popups.is_empty()
            || !pending_messages.is_empty()
            || !pending_window_closes.is_empty()
            || !pending_window_navigations.is_empty()
            || !pending_service_worker_open_windows.is_empty()
            || !pending_service_worker_client_messages.is_empty()
            || !pending_worker_coordinator_effects.is_empty()
        {
            processed = processed.saturating_add(1);
            if processed > NATIVE_MAX_TARGETS.saturating_mul(8) {
                return Err(BrowserBackendError::SelectionFailed {
                    reason: "native browser-effect cascade exceeded its bounded limit".into(),
                });
            }
            let Some(source) = next_ready_native_browser_effect_source(
                &mut next_source,
                NativeBrowserEffectReadiness {
                    popup: !pending_popups.is_empty(),
                    message: !pending_messages.is_empty(),
                    navigation: !pending_window_navigations.is_empty(),
                    close: !pending_window_closes.is_empty(),
                    service_worker_open_window: !pending_service_worker_open_windows.is_empty(),
                    service_worker_client_message: !pending_service_worker_client_messages
                        .is_empty(),
                    page_message_port: !pending_worker_coordinator_effects.is_empty(),
                },
            ) else {
                break;
            };
            match source {
                NativeBrowserEffectSource::Popup => {
                    let request = pending_popups
                        .pop_front()
                        .expect("popup queue is non-empty after source selection");
                    let navigation = native_navigation_request_from_popup(&request)?;
                    let name = native_popup_name(&request.target);
                    if let Some(name) = name.as_deref()
                        && let Some((target_id, active)) = self.target_named(name)?
                    {
                        let (
                            _,
                            nested,
                            nested_messages,
                            nested_window_closes,
                            nested_window_navigations,
                            nested_service_worker_open_windows,
                            nested_service_worker_client_messages,
                            nested_page_message_port_commands,
                        ) = self
                            .navigate_named_target(&target_id, active, &navigation)
                            .await?;
                        self.bind_window_handle(&request, &target_id)?;
                        pending_popups.extend(nested);
                        pending_messages.extend(nested_messages);
                        pending_window_closes.extend(nested_window_closes);
                        pending_window_navigations.extend(nested_window_navigations);
                        pending_service_worker_open_windows
                            .extend(nested_service_worker_open_windows);
                        pending_service_worker_client_messages
                            .extend(nested_service_worker_client_messages);
                        pending_worker_coordinator_effects
                            .extend(nested_page_message_port_commands);
                        continue;
                    }
                    match self
                        .create_target_named(
                            &navigation,
                            name,
                            Some(request.source_context_id.clone()),
                        )
                        .await
                    {
                        Ok((
                            target,
                            nested,
                            nested_messages,
                            nested_window_closes,
                            nested_window_navigations,
                            nested_service_worker_open_windows,
                            nested_service_worker_client_messages,
                            nested_page_message_port_commands,
                        )) => {
                            self.bind_window_handle(&request, &target.id)?;
                            created.push(target);
                            pending_popups.extend(nested);
                            pending_messages.extend(nested_messages);
                            pending_window_closes.extend(nested_window_closes);
                            pending_window_navigations.extend(nested_window_navigations);
                            pending_service_worker_open_windows
                                .extend(nested_service_worker_open_windows);
                            pending_service_worker_client_messages
                                .extend(nested_service_worker_client_messages);
                            pending_worker_coordinator_effects
                                .extend(nested_page_message_port_commands);
                        }
                        Err(error) => {
                            for target in created {
                                let _ = self.close_target(&target.id).await;
                            }
                            return Err(error);
                        }
                    }
                }
                NativeBrowserEffectSource::Message => {
                    let message = pending_messages
                        .pop_front()
                        .expect("message queue is non-empty after source selection");
                    let (
                        nested_popups,
                        nested_messages,
                        nested_window_closes,
                        nested_window_navigations,
                        nested_service_worker_open_windows,
                        nested_service_worker_client_messages,
                        nested_page_message_port_commands,
                    ) = self.deliver_post_message(message).await?;
                    pending_popups.extend(nested_popups);
                    pending_messages.extend(nested_messages);
                    pending_window_closes.extend(nested_window_closes);
                    pending_window_navigations.extend(nested_window_navigations);
                    pending_service_worker_open_windows.extend(nested_service_worker_open_windows);
                    pending_service_worker_client_messages
                        .extend(nested_service_worker_client_messages);
                    pending_worker_coordinator_effects.extend(nested_page_message_port_commands);
                }
                NativeBrowserEffectSource::Navigation => {
                    let navigation = pending_window_navigations
                        .pop_front()
                        .expect("navigation queue is non-empty after source selection");
                    let navigation_request = native_navigation_request_from_window(&navigation)?;
                    if let Some(frame_id) = navigation.target_context_id.as_deref()
                        && let Some(route) = self.frame_route(frame_id)?
                    {
                        let (
                            nested_popups,
                            nested_messages,
                            nested_window_closes,
                            nested_window_navigations,
                            nested_service_worker_open_windows,
                            nested_service_worker_client_messages,
                            nested_page_message_port_commands,
                        ) = Box::pin(self.navigate_frame_target(
                            route,
                            frame_id,
                            &navigation.source_context_id,
                            &navigation_request,
                        ))
                        .await?;
                        pending_popups.extend(nested_popups);
                        pending_messages.extend(nested_messages);
                        pending_window_closes.extend(nested_window_closes);
                        pending_window_navigations.extend(nested_window_navigations);
                        pending_service_worker_open_windows
                            .extend(nested_service_worker_open_windows);
                        pending_service_worker_client_messages
                            .extend(nested_service_worker_client_messages);
                        pending_worker_coordinator_effects
                            .extend(nested_page_message_port_commands);
                        continue;
                    }
                    let Some((target_id, active)) = self.window_navigation_target(&navigation)?
                    else {
                        continue;
                    };
                    let (
                        _,
                        nested,
                        nested_messages,
                        nested_closes,
                        nested_navigations,
                        nested_service_worker_open_windows,
                        nested_service_worker_client_messages,
                        nested_page_message_port_commands,
                    ) = self
                        .navigate_named_target(&target_id, active, &navigation_request)
                        .await?;
                    pending_popups.extend(nested);
                    pending_messages.extend(nested_messages);
                    pending_window_closes.extend(nested_closes);
                    pending_window_navigations.extend(nested_navigations);
                    pending_service_worker_open_windows.extend(nested_service_worker_open_windows);
                    pending_service_worker_client_messages
                        .extend(nested_service_worker_client_messages);
                    pending_worker_coordinator_effects.extend(nested_page_message_port_commands);
                }
                NativeBrowserEffectSource::Close => {
                    let request = pending_window_closes
                        .pop_front()
                        .expect("close queue is non-empty after source selection");
                    if let Some((target_id, _)) = self.window_close_target(&request)? {
                        self.close_target(&target_id).await?;
                        created.retain(|target| target.id != target_id);
                    }
                }
                NativeBrowserEffectSource::ServiceWorkerOpenWindow => {
                    let request = pending_service_worker_open_windows.pop_front().expect(
                        "service worker openWindow queue is non-empty after source selection",
                    );
                    let (
                        target,
                        nested,
                        nested_messages,
                        nested_window_closes,
                        nested_window_navigations,
                        nested_service_worker_open_windows,
                        nested_service_worker_client_messages,
                        nested_page_message_port_commands,
                    ) = self
                        .create_target_named(
                            &NativeNavigationRequest::get(request.url.clone()),
                            None,
                            Some(request.source_context_id.clone()),
                        )
                        .await?;
                    self.synchronize_native_service_worker_clients().await?;
                    let client_owner = {
                        let targets = self.lock_targets(BackendOperation::Contexts)?;
                        let parked = targets.parked.get(&target.id).ok_or_else(|| {
                            BrowserBackendError::SelectionFailed {
                                reason: "native service worker openWindow target disappeared before resolution".into(),
                            }
                        })?;
                        Arc::clone(&parked.engine)
                    };
                    let client = lock_native_engine_owner(&client_owner)
                        .await
                        .service_worker_client_state("top-level", false);
                    let window = serde_json::json!({
                        "clientId": client.id,
                        "clientUrl": client.url,
                        "clientType": client.client_type,
                        "frameType": client.frame_type,
                        "visibilityState": client.visibility_state,
                        "focused": client.focused,
                    });
                    let resolved =
                        Box::pin(self.resolve_service_worker_open_window(&request, window)).await?;
                    created.push(target);
                    pending_popups.extend(nested);
                    pending_messages.extend(nested_messages);
                    pending_window_closes.extend(nested_window_closes);
                    pending_window_navigations.extend(nested_window_navigations);
                    pending_service_worker_open_windows.extend(nested_service_worker_open_windows);
                    pending_service_worker_client_messages
                        .extend(nested_service_worker_client_messages);
                    pending_worker_coordinator_effects.extend(nested_page_message_port_commands);
                    pending_popups.extend(resolved.0);
                    pending_messages.extend(resolved.1);
                    pending_window_closes.extend(resolved.2);
                    pending_window_navigations.extend(resolved.3);
                    pending_service_worker_open_windows.extend(resolved.4);
                    pending_service_worker_client_messages.extend(resolved.5);
                    pending_worker_coordinator_effects.extend(resolved.6);
                }
                NativeBrowserEffectSource::ServiceWorkerClientMessage => {
                    let message = pending_service_worker_client_messages.pop_front().expect(
                        "service worker client message queue is non-empty after source selection",
                    );
                    let nested = self.deliver_service_worker_client_message(message).await?;
                    pending_popups.extend(nested.0);
                    pending_messages.extend(nested.1);
                    pending_window_closes.extend(nested.2);
                    pending_window_navigations.extend(nested.3);
                    pending_service_worker_open_windows.extend(nested.4);
                    pending_service_worker_client_messages.extend(nested.5);
                    pending_worker_coordinator_effects.extend(nested.6);
                }
                NativeBrowserEffectSource::PageMessagePort => {
                    let effect = pending_worker_coordinator_effects.pop_front().expect(
                        "native worker coordinator effect queue is non-empty after source selection",
                    );
                    let nested = match effect {
                        NativeWorkerCoordinatorEffect::PageMessagePort(command) => {
                            if self.is_shared_worker_page_port(&command).await? {
                                self.deliver_shared_worker_page_message_port(command)
                                    .await?
                            } else if command.close {
                                NativeQueuedBrowserEffects::default()
                            } else {
                                self.deliver_page_message_port(command).await?
                            }
                        }
                        NativeWorkerCoordinatorEffect::PageCookieChanges { changes } => {
                            self.deliver_page_cookie_changes(changes).await?
                        }
                        NativeWorkerCoordinatorEffect::SharedWorkerMessage(command) => {
                            self.deliver_page_message_port(command).await?
                        }
                        NativeWorkerCoordinatorEffect::SharedWorkerCreate(request) => {
                            self.create_shared_worker_connection(request).await?
                        }
                        NativeWorkerCoordinatorEffect::SharedWorkerError { route, message } => {
                            self.deliver_shared_worker_error(route, message).await?
                        }
                        NativeWorkerCoordinatorEffect::SharedWorkerCookieChanges { changes } => {
                            self.deliver_shared_worker_cookie_changes(changes).await?
                        }
                    };
                    pending_popups.extend(nested.0);
                    pending_messages.extend(nested.1);
                    pending_window_closes.extend(nested.2);
                    pending_window_navigations.extend(nested.3);
                    pending_service_worker_open_windows.extend(nested.4);
                    pending_service_worker_client_messages.extend(nested.5);
                    pending_worker_coordinator_effects.extend(nested.6);
                }
            }
        }
        *self
            .browser_effect_cursor
            .lock()
            .map_err(|_| poisoned_lock_error(BackendOperation::Effects, "browser effect"))? =
            next_source;
        Ok(created)
    }

    async fn resolve_service_worker_open_window(
        &self,
        request: &NativeServiceWorkerOpenWindowRequest,
        window: serde_json::Value,
    ) -> Result<NativeQueuedBrowserEffects, BrowserBackendError> {
        if request.worker_id == 0 || request.request_id == 0 {
            return Err(BrowserBackendError::InvalidConfiguration {
                field: "service worker openWindow request".into(),
                reason: "worker and request ids must be positive".into(),
            });
        }
        validate_native_topology_id(&request.source_context_id)?;
        validate_native_topology_id(&request.source_frame_id)?;
        let route = self.frame_route(&request.source_frame_id)?.ok_or_else(|| {
            BrowserBackendError::SelectionFailed {
                reason: "service worker openWindow source frame disappeared before resolution"
                    .into(),
            }
        })?;
        let (effects, owner_id, window_name) = match route {
            NativeFrameRoute::ActiveSelected => {
                let mut engine = self.lock_engine_raw(BackendOperation::Script).await?;
                require_context_id(&request.source_context_id, &engine.config().context_id)?;
                Box::pin(engine.resolve_service_worker_open_window_async(
                    request.worker_id,
                    request.request_id,
                    window.clone(),
                ))
                .await
                .map_err(native_error)?;
                let owner_id = engine.config().context_id.clone();
                let (effects, window_name) = take_native_browser_effects(&mut engine)?;
                (effects, owner_id, window_name)
            }
            NativeFrameRoute::ActiveParked => {
                let mut targets = self.lock_targets(BackendOperation::Script)?;
                let owner_id = targets.active_target_id.clone().ok_or_else(|| {
                    BrowserBackendError::SelectionFailed {
                        reason: "service worker openWindow owner target disappeared".into(),
                    }
                })?;
                require_context_id(&request.source_context_id, &owner_id)?;
                let frame = targets
                    .active_frames
                    .parked
                    .get_mut(&request.source_frame_id)
                    .ok_or_else(|| BrowserBackendError::SelectionFailed {
                        reason: "service worker openWindow source frame disappeared".into(),
                    })?;
                let mut frame_engine = lock_native_engine_owner(&frame.engine).await;
                Box::pin(frame_engine.resolve_service_worker_open_window_async(
                    request.worker_id,
                    request.request_id,
                    window.clone(),
                ))
                .await
                .map_err(native_error)?;
                let (effects, window_name) = take_native_browser_effects(&mut frame_engine)?;
                (effects, owner_id, window_name)
            }
            NativeFrameRoute::ParkedSelected { target_id } => {
                require_context_id(&request.source_context_id, &target_id)?;
                let mut targets = self.lock_targets(BackendOperation::Script)?;
                let target = targets.parked.get_mut(&target_id).ok_or_else(|| {
                    BrowserBackendError::SelectionFailed {
                        reason: "service worker openWindow owner target disappeared".into(),
                    }
                })?;
                let mut target_engine = lock_native_engine_owner(&target.engine).await;
                Box::pin(target_engine.resolve_service_worker_open_window_async(
                    request.worker_id,
                    request.request_id,
                    window.clone(),
                ))
                .await
                .map_err(native_error)?;
                let (effects, window_name) = take_native_browser_effects(&mut target_engine)?;
                (effects, target_id, window_name)
            }
            NativeFrameRoute::ParkedParked { target_id } => {
                require_context_id(&request.source_context_id, &target_id)?;
                let mut targets = self.lock_targets(BackendOperation::Script)?;
                let target = targets.parked.get_mut(&target_id).ok_or_else(|| {
                    BrowserBackendError::SelectionFailed {
                        reason: "service worker openWindow owner target disappeared".into(),
                    }
                })?;
                let frame = target
                    .frames
                    .parked
                    .get_mut(&request.source_frame_id)
                    .ok_or_else(|| BrowserBackendError::SelectionFailed {
                        reason: "service worker openWindow source frame disappeared".into(),
                    })?;
                let mut frame_engine = lock_native_engine_owner(&frame.engine).await;
                Box::pin(frame_engine.resolve_service_worker_open_window_async(
                    request.worker_id,
                    request.request_id,
                    window,
                ))
                .await
                .map_err(native_error)?;
                let (effects, window_name) = take_native_browser_effects(&mut frame_engine)?;
                (effects, target_id, window_name)
            }
        };
        self.sync_target_name(&owner_id, &window_name)?;
        Ok(effects)
    }

    async fn deliver_service_worker_client_message(
        &self,
        message: NativeServiceWorkerClientMessage,
    ) -> Result<NativeQueuedBrowserEffects, BrowserBackendError> {
        if message.worker_id == 0 || message.client_id.is_empty() {
            return Err(BrowserBackendError::InvalidConfiguration {
                field: "service worker client message".into(),
                reason: "worker and client identifiers must be present".into(),
            });
        }
        let Some((route, frame_id)) = self.service_worker_client_route(&message.client_id).await?
        else {
            return Err(BrowserBackendError::SelectionFailed {
                reason: "service worker client disappeared before message delivery".into(),
            });
        };
        let (effects, owner_id, window_name) = match route {
            NativeFrameRoute::ActiveSelected => {
                let mut engine = self.lock_engine_raw(BackendOperation::Script).await?;
                engine
                    .dispatch_service_worker_client_message_async(message)
                    .await
                    .map_err(native_error)?;
                let owner_id = engine.config().context_id.clone();
                let (effects, window_name) = take_native_browser_effects(&mut engine)?;
                (effects, owner_id, window_name)
            }
            NativeFrameRoute::ActiveParked => {
                let mut targets = self.lock_targets(BackendOperation::Script)?;
                let owner_id = targets.active_target_id.clone().ok_or_else(|| {
                    BrowserBackendError::SelectionFailed {
                        reason: "service worker client owner target disappeared".into(),
                    }
                })?;
                let frame = targets
                    .active_frames
                    .parked
                    .get_mut(&frame_id)
                    .ok_or_else(|| BrowserBackendError::SelectionFailed {
                        reason: "service worker client frame disappeared".into(),
                    })?;
                let mut frame_engine = lock_native_engine_owner(&frame.engine).await;
                frame_engine
                    .dispatch_service_worker_client_message_async(message)
                    .await
                    .map_err(native_error)?;
                let (effects, window_name) = take_native_browser_effects(&mut frame_engine)?;
                (effects, owner_id, window_name)
            }
            NativeFrameRoute::ParkedSelected { target_id } => {
                let mut targets = self.lock_targets(BackendOperation::Script)?;
                let target = targets.parked.get_mut(&target_id).ok_or_else(|| {
                    BrowserBackendError::SelectionFailed {
                        reason: "service worker client owner target disappeared".into(),
                    }
                })?;
                let mut target_engine = lock_native_engine_owner(&target.engine).await;
                target_engine
                    .dispatch_service_worker_client_message_async(message)
                    .await
                    .map_err(native_error)?;
                let (effects, window_name) = take_native_browser_effects(&mut target_engine)?;
                (effects, target_id, window_name)
            }
            NativeFrameRoute::ParkedParked { target_id } => {
                let mut targets = self.lock_targets(BackendOperation::Script)?;
                let target = targets.parked.get_mut(&target_id).ok_or_else(|| {
                    BrowserBackendError::SelectionFailed {
                        reason: "service worker client owner target disappeared".into(),
                    }
                })?;
                let frame = target.frames.parked.get_mut(&frame_id).ok_or_else(|| {
                    BrowserBackendError::SelectionFailed {
                        reason: "service worker client frame disappeared".into(),
                    }
                })?;
                let mut frame_engine = lock_native_engine_owner(&frame.engine).await;
                frame_engine
                    .dispatch_service_worker_client_message_async(message)
                    .await
                    .map_err(native_error)?;
                let (effects, window_name) = take_native_browser_effects(&mut frame_engine)?;
                (effects, target_id, window_name)
            }
        };
        self.sync_target_name(&owner_id, &window_name)?;
        Ok(effects)
    }

    fn bind_window_handle(
        &self,
        request: &NativePopupRequest,
        target_id: &str,
    ) -> Result<(), BrowserBackendError> {
        let Some(handle) = request.handle.as_deref() else {
            return Ok(());
        };
        if handle.is_empty() {
            return Ok(());
        }
        validate_native_topology_id(&request.source_context_id)?;
        validate_native_topology_id(handle)?;
        let mut targets = self.lock_targets(BackendOperation::Contexts)?;
        targets.window_handles.insert(
            (request.source_context_id.clone(), handle.to_owned()),
            target_id.to_owned(),
        );
        Ok(())
    }

    async fn window_proxy_updates(
        &self,
        source_id: &str,
    ) -> Result<Vec<NativeWindowProxyUpdate>, BrowserBackendError> {
        let (active_target_id, active_name, active_owner, parked_targets, closed_targets, handles) = {
            let targets = self.lock_targets(BackendOperation::Script)?;
            let Some(active_target_id) = targets.active_target_id.clone() else {
                return Ok(Vec::new());
            };
            let active_owner = self
                .engine
                .lock()
                .map_err(|_| poisoned_lock_error(BackendOperation::Script, "engine"))?
                .clone();
            let parked_targets = targets
                .parked
                .iter()
                .map(|(target_id, target)| {
                    (
                        target_id.clone(),
                        target.name.clone().unwrap_or_default(),
                        Arc::clone(&target.engine),
                    )
                })
                .collect::<Vec<_>>();
            let closed_targets = targets
                .closed
                .iter()
                .map(|(target_id, target)| {
                    (target_id.clone(), target.url.clone(), target.name.clone())
                })
                .collect::<Vec<_>>();
            let handles = targets
                .window_handles
                .iter()
                .map(|(key, target_id)| (key.clone(), target_id.clone()))
                .collect::<Vec<_>>();
            (
                active_target_id,
                targets.active_name.clone().unwrap_or_default(),
                active_owner,
                parked_targets,
                closed_targets,
                handles,
            )
        };
        let active_engine = lock_native_engine_owner(&active_owner).await;
        let active_url = active_engine.context().map_err(native_error)?.url;
        let mut snapshots = BTreeMap::new();
        snapshots.insert(active_target_id.clone(), (active_url, active_name, false));
        for (target_id, name, owner) in parked_targets {
            let context = lock_native_engine_owner(&owner)
                .await
                .context()
                .map_err(native_error)?;
            snapshots.insert(target_id, (context.url, name, false));
        }
        for (target_id, url, name) in closed_targets {
            snapshots.insert(target_id, (url, name, true));
        }

        let mut updates = Vec::with_capacity(snapshots.len() + handles.len());
        for (target_id, (url, name, closed)) in &snapshots {
            updates.push(NativeWindowProxyUpdate {
                cache_key: format!("{target_id}\\u0000"),
                target_context_id: target_id.clone(),
                href: url.clone(),
                name: name.clone(),
                closed: *closed,
            });
        }
        for ((handle_source_id, handle), target_id) in &handles {
            if handle_source_id != source_id {
                continue;
            }
            let Some((url, name, closed)) = snapshots.get(target_id) else {
                continue;
            };
            updates.push(NativeWindowProxyUpdate {
                cache_key: format!("\\u0000{handle}"),
                target_context_id: target_id.clone(),
                href: url.clone(),
                name: name.clone(),
                closed: *closed,
            });
        }
        if updates.len() > MAX_NATIVE_EFFECTS {
            return Err(BrowserBackendError::UnsupportedOperation {
                operation: "WindowProxy synchronization".into(),
                reason: format!(
                    "native WindowProxy update set exceeded its bounded limit ({MAX_NATIVE_EFFECTS})"
                ),
            });
        }
        Ok(updates)
    }

    async fn active_window_proxy_updates(
        &self,
    ) -> Result<Vec<NativeWindowProxyUpdate>, BrowserBackendError> {
        let source_id = self
            .lock_targets(BackendOperation::Script)?
            .active_target_id
            .clone();
        match source_id {
            Some(id) => self.window_proxy_updates(&id).await,
            None => Ok(Vec::new()),
        }
    }

    fn target_named(&self, name: &str) -> Result<Option<(String, bool)>, BrowserBackendError> {
        let targets = self.lock_targets(BackendOperation::Contexts)?;
        if targets.active_name.as_deref() == Some(name) {
            return Ok(targets
                .active_target_id
                .as_ref()
                .map(|target_id| (target_id.clone(), true)));
        }
        Ok(targets
            .parked
            .iter()
            .find(|(_, target)| target.name.as_deref() == Some(name))
            .map(|(target_id, _)| (target_id.clone(), false)))
    }

    fn sync_target_name(&self, target_id: &str, name: &str) -> Result<(), BrowserBackendError> {
        validate_native_topology_id(target_id)?;
        if !name.is_empty() {
            validate_native_popup_name(name)?;
        }
        let mut targets = self.lock_targets(BackendOperation::Contexts)?;
        let target_name = native_window_name(name);
        if targets.active_target_id.as_deref() == Some(target_id) {
            targets.active_name = target_name;
        } else if let Some(target) = targets.parked.get_mut(target_id) {
            target.name = target_name;
        }
        Ok(())
    }

    fn message_target(
        &self,
        message: &NativePostMessageRequest,
    ) -> Result<Option<(String, bool)>, BrowserBackendError> {
        let targets = self.lock_targets(BackendOperation::Contexts)?;
        if let Some(target_id) = message.target_context_id.as_deref() {
            validate_native_topology_id(target_id)?;
            if targets.active_target_id.as_deref() == Some(target_id) {
                return Ok(Some((target_id.to_owned(), true)));
            }
            return Ok(targets
                .parked
                .contains_key(target_id)
                .then(|| (target_id.to_owned(), false)));
        }
        if message.target.is_empty() || message.source_context_id.is_empty() {
            return Ok(None);
        }
        if let Some(target_id) = targets
            .window_handles
            .get(&(message.source_context_id.clone(), message.target.clone()))
        {
            let active = targets.active_target_id.as_deref() == Some(target_id.as_str());
            if active || targets.parked.contains_key(target_id) {
                return Ok(Some((target_id.clone(), active)));
            }
            return Ok(None);
        }
        drop(targets);
        self.target_named(&message.target)
    }

    fn window_close_target(
        &self,
        request: &NativeWindowCloseRequest,
    ) -> Result<Option<(String, bool)>, BrowserBackendError> {
        let targets = self.lock_targets(BackendOperation::Close)?;
        if let Some(target_id) = request.target_context_id.as_deref() {
            validate_native_topology_id(target_id)?;
            if targets.active_target_id.as_deref() == Some(target_id) {
                return Ok(Some((target_id.to_owned(), true)));
            }
            return Ok(targets
                .parked
                .contains_key(target_id)
                .then(|| (target_id.to_owned(), false)));
        }
        if request.target.is_empty() || request.source_context_id.is_empty() {
            return Ok(None);
        }
        if let Some(target_id) = targets
            .window_handles
            .get(&(request.source_context_id.clone(), request.target.clone()))
        {
            let active = targets.active_target_id.as_deref() == Some(target_id.as_str());
            if active || targets.parked.contains_key(target_id) {
                return Ok(Some((target_id.clone(), active)));
            }
            return Ok(None);
        }
        drop(targets);
        self.target_named(&request.target)
    }

    fn window_navigation_target(
        &self,
        request: &NativeWindowNavigationRequest,
    ) -> Result<Option<(String, bool)>, BrowserBackendError> {
        let targets = self.lock_targets(BackendOperation::Navigate)?;
        if let Some(target_id) = request.target_context_id.as_deref() {
            validate_native_topology_id(target_id)?;
            if targets.active_target_id.as_deref() == Some(target_id) {
                return Ok(Some((target_id.to_owned(), true)));
            }
            return Ok(targets
                .parked
                .contains_key(target_id)
                .then(|| (target_id.to_owned(), false)));
        }
        if request.target.is_empty() || request.source_context_id.is_empty() {
            return Ok(None);
        }
        if let Some(target_id) = targets
            .window_handles
            .get(&(request.source_context_id.clone(), request.target.clone()))
        {
            let active = targets.active_target_id.as_deref() == Some(target_id.as_str());
            if active || targets.parked.contains_key(target_id) {
                return Ok(Some((target_id.clone(), active)));
            }
            return Ok(None);
        }
        drop(targets);
        self.target_named(&request.target)
    }

    async fn frame_owner_identity(
        &self,
        frame_id: &str,
    ) -> Result<Option<(String, u32)>, BrowserBackendError> {
        let Some(owner) = self.engine_owner_for_frame(frame_id, BackendOperation::Script)? else {
            return Ok(None);
        };
        let owner = lock_native_engine_owner(&owner).await;
        Ok(Some((
            owner.config().context_id.clone(),
            owner.document_generation().map_err(native_error)?,
        )))
    }

    async fn register_page_message_port_routes(
        &self,
        source_context_id: &str,
        source_frame_id: &str,
        transfers: &[super::native_engine::NativeMessagePortTransfer],
    ) -> Result<(), BrowserBackendError> {
        if transfers.is_empty() {
            return Ok(());
        }
        validate_native_topology_id(source_context_id)?;
        validate_native_topology_id(source_frame_id)?;
        validate_message_port_transfers(transfers).map_err(native_error)?;
        let Some((owner_context_id, _)) = self.frame_owner_identity(source_frame_id).await? else {
            return Ok(());
        };
        if owner_context_id != source_context_id {
            return Err(BrowserBackendError::SelectionFailed {
                reason: "native MessagePort source frame does not belong to its context".into(),
            });
        }
        self.prune_page_message_port_routes().await?;
        self.insert_page_message_port_routes(source_context_id, source_frame_id, transfers)
    }

    fn insert_page_message_port_routes(
        &self,
        source_context_id: &str,
        source_frame_id: &str,
        transfers: &[super::native_engine::NativeMessagePortTransfer],
    ) -> Result<(), BrowserBackendError> {
        if transfers.is_empty() {
            return Ok(());
        }
        validate_native_topology_id(source_context_id)?;
        validate_native_topology_id(source_frame_id)?;
        validate_message_port_transfers(transfers).map_err(native_error)?;
        let mut routes = self
            .page_message_port_routes
            .lock()
            .map_err(|_| poisoned_lock_error(BackendOperation::Script, "page MessagePort route"))?;
        if transfers.len() > NATIVE_MAX_MESSAGE_PORT_ROUTES.saturating_sub(routes.len()) {
            return Err(BrowserBackendError::SelectionFailed {
                reason: format!(
                    "native MessagePort route limit reached ({NATIVE_MAX_MESSAGE_PORT_ROUTES})"
                ),
            });
        }
        if transfers
            .iter()
            .any(|transfer| routes.contains_key(&transfer.bridge_key))
        {
            return Err(BrowserBackendError::InvalidConfiguration {
                field: "native MessagePort transfer".into(),
                reason: "bridge key was already routed".into(),
            });
        }
        for transfer in transfers {
            routes.insert(
                transfer.bridge_key.clone(),
                NativePageMessagePortRoute {
                    context_id: source_context_id.to_owned(),
                    frame_id: source_frame_id.to_owned(),
                },
            );
        }
        Ok(())
    }

    /// Commit SharedWorker route state while the exact source engine owner's
    /// async mutex is held. This synchronous section is the creation
    /// linearization point: navigation cannot replace the document between
    /// generation validation and route registration. Do not add an await
    /// while any of these shared locks are held.
    fn register_shared_worker_connection_with_owner_locked(
        &self,
        source_engine: &tokio::sync::OwnedMutexGuard<NativeEngine>,
        request: &NativeSharedWorkerCreateRequest,
    ) -> Result<(u32, NativeSharedWorkerPageRoute), BrowserBackendError> {
        let source_context = source_engine.config().context_id.as_str();
        let source_generation = source_engine.document_generation().map_err(native_error)?;
        if source_context != request.source_context_id
            || source_generation != request.document_generation
        {
            return Err(BrowserBackendError::SelectionFailed {
                reason: format!(
                    "native SharedWorker source owner {}:{} changed before route registration",
                    request.source_context_id, request.source_frame_id
                ),
            });
        }
        validate_message_port_transfers(std::slice::from_ref(&request.transfer_port))
            .map_err(native_error)?;

        let mut coordinator = self.shared_workers.lock().map_err(|_| {
            poisoned_lock_error(BackendOperation::Script, "SharedWorker coordinator")
        })?;
        let (connection_id, next_connection_id) =
            preflight_shared_worker_connection_id(&coordinator, &request.transfer_port.bridge_key)?;
        let page_route = NativeSharedWorkerPageRoute {
            context_id: request.source_context_id.clone(),
            frame_id: request.source_frame_id.clone(),
            document_generation: request.document_generation,
        };

        // Route insertion validates capacity and bridge uniqueness before it
        // mutates the map. All fallible coordinator preflight is complete, so
        // successful insertion is followed only by infallible state updates.
        self.insert_page_message_port_routes(
            &request.source_context_id,
            &request.source_frame_id,
            std::slice::from_ref(&request.transfer_port),
        )?;
        coordinator.next_connection_id = next_connection_id;
        coordinator
            .page_ports
            .insert(request.transfer_port.bridge_key.clone(), page_route.clone());

        Ok((connection_id, page_route))
    }

    async fn page_message_port_route(
        &self,
        bridge_key: &str,
    ) -> Result<Option<NativePageMessagePortRoute>, BrowserBackendError> {
        let bridge_key = bridge_key.to_owned();
        let route = self
            .page_message_port_routes
            .lock()
            .map_err(|_| poisoned_lock_error(BackendOperation::Script, "page MessagePort route"))?
            .get(&bridge_key)
            .cloned();
        let Some(route) = route else {
            return Ok(None);
        };
        let owner = self.engine_owner_for_frame(&route.frame_id, BackendOperation::Script)?;
        let Some(owner) = owner else {
            self.remove_page_message_port_route(&bridge_key)?;
            return Ok(None);
        };
        let owner_context_id = lock_native_engine_owner(&owner)
            .await
            .config()
            .context_id
            .clone();
        // The target-registry lookup happens only after the async owner guard
        // is released, preserving the established targets -> owner lock order.
        if owner_context_id == route.context_id && self.frame_route(&route.frame_id)?.is_some() {
            return Ok(Some(route));
        }
        self.page_message_port_routes
            .lock()
            .map_err(|_| poisoned_lock_error(BackendOperation::Script, "page MessagePort route"))?
            .remove(&bridge_key);
        Ok(None)
    }

    fn remove_page_message_port_route(&self, bridge_key: &str) -> Result<(), BrowserBackendError> {
        self.page_message_port_routes
            .lock()
            .map_err(|_| poisoned_lock_error(BackendOperation::Script, "page MessagePort route"))?
            .remove(bridge_key);
        Ok(())
    }

    fn rollback_shared_worker_route_registration(&self, bridge_key: &str) {
        self.page_message_port_routes
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .remove(bridge_key);
        self.shared_workers
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .page_ports
            .remove(bridge_key);
    }

    fn clear_page_message_port_routes_for_frame(
        &self,
        frame_id: &str,
    ) -> Result<(), BrowserBackendError> {
        validate_native_topology_id(frame_id)?;
        self.page_message_port_routes
            .lock()
            .map_err(|_| poisoned_lock_error(BackendOperation::Script, "page MessagePort route"))?
            .retain(|_, route| route.frame_id != frame_id);
        self.shared_workers
            .lock()
            .map_err(|_| poisoned_lock_error(BackendOperation::Script, "SharedWorker coordinator"))?
            .page_ports
            .retain(|_, route| route.frame_id != frame_id);
        Ok(())
    }

    fn clear_page_message_port_routes_for_context(
        &self,
        context_id: &str,
    ) -> Result<(), BrowserBackendError> {
        validate_native_topology_id(context_id)?;
        self.page_message_port_routes
            .lock()
            .map_err(|_| poisoned_lock_error(BackendOperation::Script, "page MessagePort route"))?
            .retain(|_, route| route.context_id != context_id);
        self.shared_workers
            .lock()
            .map_err(|_| poisoned_lock_error(BackendOperation::Script, "SharedWorker coordinator"))?
            .page_ports
            .retain(|_, route| route.context_id != context_id);
        Ok(())
    }

    async fn close_shared_worker_owners_for_context(
        &self,
        context_id: &str,
    ) -> Result<(), BrowserBackendError> {
        validate_native_topology_id(context_id)?;
        let bridge_keys = {
            let workers = self.shared_workers.lock().map_err(|_| {
                poisoned_lock_error(BackendOperation::Close, "SharedWorker coordinator")
            })?;
            workers
                .page_ports
                .iter()
                .filter_map(|(bridge_key, route)| {
                    (route.context_id == context_id).then_some(bridge_key.clone())
                })
                .collect::<Vec<_>>()
        };
        self.clear_page_message_port_routes_for_context(context_id)?;

        let mut first_error = None;
        for bridge_key in bridge_keys {
            let (close_result, effects) = {
                let mut coordinator = self.shared_workers.lock().map_err(|_| {
                    poisoned_lock_error(BackendOperation::Close, "SharedWorker coordinator")
                })?;
                let result = {
                    let NativeSharedWorkerCoordinator {
                        registry, loader, ..
                    } = &mut *coordinator;
                    registry
                        .apply_page_message_port_commands(
                            vec![NativeScriptCommand::MessagePortClose {
                                bridge_key,
                                worker_id: None,
                            }],
                            loader,
                        )
                        .await
                };
                let effects = take_shared_worker_page_messages(&mut coordinator);
                (result, effects)
            };
            if let Err(error) = close_result {
                first_error.get_or_insert_with(|| native_error(error));
            }
            let (
                popups,
                messages,
                closes,
                navigations,
                service_worker_windows,
                service_worker_messages,
                _,
            ) = NativeQueuedBrowserEffects::default();
            if let Err(error) = Box::pin(self.process_pending_browser_effects((
                popups,
                messages,
                closes,
                navigations,
                service_worker_windows,
                service_worker_messages,
                effects,
            )))
            .await
            {
                first_error.get_or_insert(error);
            }
        }

        {
            let mut coordinator = self.shared_workers.lock().map_err(|_| {
                poisoned_lock_error(BackendOperation::Close, "SharedWorker coordinator")
            })?;
            let unowned = coordinator
                .registry
                .remove_shared_worker_owners_for_context(context_id);
            for worker_id in unowned {
                coordinator.terminate_unowned_shared_worker(worker_id);
            }
            let NativeSharedWorkerCoordinator {
                registry,
                page_ports,
                ..
            } = &mut *coordinator;
            page_ports
                .retain(|bridge_key, _| registry.shared_worker_id_for_port(bridge_key).is_some());
        }

        first_error.map_or(Ok(()), Err)
    }

    async fn close_shared_worker_owners_for_document(
        &self,
        context_id: &str,
        frame_id: &str,
        document_generation: u32,
    ) -> Result<(), BrowserBackendError> {
        validate_native_topology_id(context_id)?;
        validate_native_topology_id(frame_id)?;
        if document_generation == 0 {
            return Err(BrowserBackendError::InvalidConfiguration {
                field: "native SharedWorker owner Document generation".into(),
                reason: "must be positive".into(),
            });
        }
        let bridge_keys = {
            let workers = self.shared_workers.lock().map_err(|_| {
                poisoned_lock_error(BackendOperation::Navigate, "SharedWorker coordinator")
            })?;
            workers
                .page_ports
                .iter()
                .filter_map(|(bridge_key, route)| {
                    (route.context_id == context_id
                        && route.frame_id == frame_id
                        && route.document_generation == document_generation)
                        .then_some(bridge_key.clone())
                })
                .collect::<Vec<_>>()
        };
        let close_result = self.close_shared_worker_bridges(bridge_keys).await;
        let owner_result =
            self.remove_shared_worker_document_owner(context_id, frame_id, document_generation);
        close_result?;
        owner_result
    }

    async fn close_shared_worker_owners_for_frame(
        &self,
        context_id: &str,
        frame_id: &str,
    ) -> Result<(), BrowserBackendError> {
        validate_native_topology_id(context_id)?;
        validate_native_topology_id(frame_id)?;
        let bridge_keys = {
            let workers = self.shared_workers.lock().map_err(|_| {
                poisoned_lock_error(BackendOperation::Navigate, "SharedWorker coordinator")
            })?;
            workers
                .page_ports
                .iter()
                .filter_map(|(bridge_key, route)| {
                    (route.context_id == context_id && route.frame_id == frame_id)
                        .then_some(bridge_key.clone())
                })
                .collect::<Vec<_>>()
        };
        let close_result = self.close_shared_worker_bridges(bridge_keys).await;
        let owner_result = self.remove_shared_worker_frame_owners(context_id, frame_id);
        close_result?;
        owner_result
    }

    async fn close_shared_worker_bridges(
        &self,
        bridge_keys: Vec<String>,
    ) -> Result<(), BrowserBackendError> {
        let bridge_keys = bridge_keys.into_iter().collect::<BTreeSet<_>>();
        if bridge_keys.is_empty() {
            return Ok(());
        }
        self.page_message_port_routes
            .lock()
            .map_err(|_| poisoned_lock_error(BackendOperation::Navigate, "page MessagePort route"))?
            .retain(|bridge_key, _| !bridge_keys.contains(bridge_key));
        self.shared_workers
            .lock()
            .map_err(|_| {
                poisoned_lock_error(BackendOperation::Navigate, "SharedWorker coordinator")
            })?
            .page_ports
            .retain(|bridge_key, _| !bridge_keys.contains(bridge_key));

        let mut first_error = None;
        for bridge_key in bridge_keys {
            let (close_result, effects) = {
                let mut coordinator = self.shared_workers.lock().map_err(|_| {
                    poisoned_lock_error(BackendOperation::Navigate, "SharedWorker coordinator")
                })?;
                let result = {
                    let NativeSharedWorkerCoordinator {
                        registry, loader, ..
                    } = &mut *coordinator;
                    registry
                        .apply_page_message_port_commands(
                            vec![NativeScriptCommand::MessagePortClose {
                                bridge_key,
                                worker_id: None,
                            }],
                            loader,
                        )
                        .await
                };
                let effects = take_shared_worker_page_messages(&mut coordinator);
                (result, effects)
            };
            if let Err(error) = close_result {
                first_error.get_or_insert_with(|| native_error(error));
            }
            let (
                popups,
                messages,
                closes,
                navigations,
                service_worker_windows,
                service_worker_messages,
                _,
            ) = NativeQueuedBrowserEffects::default();
            if let Err(error) = Box::pin(self.process_pending_browser_effects((
                popups,
                messages,
                closes,
                navigations,
                service_worker_windows,
                service_worker_messages,
                effects,
            )))
            .await
            {
                first_error.get_or_insert(error);
            }
        }
        first_error.map_or(Ok(()), Err)
    }

    fn remove_shared_worker_document_owner(
        &self,
        context_id: &str,
        frame_id: &str,
        document_generation: u32,
    ) -> Result<(), BrowserBackendError> {
        let mut coordinator = self.shared_workers.lock().map_err(|_| {
            poisoned_lock_error(BackendOperation::Navigate, "SharedWorker coordinator")
        })?;
        let unowned = coordinator
            .registry
            .remove_shared_worker_owner_for_document(context_id, frame_id, document_generation);
        for worker_id in unowned {
            coordinator
                .registry
                .terminate_unowned_shared_worker(worker_id);
        }
        let NativeSharedWorkerCoordinator {
            registry,
            page_ports,
            ..
        } = &mut *coordinator;
        page_ports.retain(|bridge_key, _| registry.shared_worker_id_for_port(bridge_key).is_some());
        Ok(())
    }

    fn remove_shared_worker_frame_owners(
        &self,
        context_id: &str,
        frame_id: &str,
    ) -> Result<(), BrowserBackendError> {
        let mut coordinator = self.shared_workers.lock().map_err(|_| {
            poisoned_lock_error(BackendOperation::Navigate, "SharedWorker coordinator")
        })?;
        let unowned = coordinator
            .registry
            .remove_shared_worker_owners_for_frame(context_id, frame_id);
        for worker_id in unowned {
            coordinator
                .registry
                .terminate_unowned_shared_worker(worker_id);
        }
        let NativeSharedWorkerCoordinator {
            registry,
            page_ports,
            ..
        } = &mut *coordinator;
        page_ports.retain(|bridge_key, _| registry.shared_worker_id_for_port(bridge_key).is_some());
        Ok(())
    }

    async fn teardown_replaced_document(
        &self,
        context_id: &str,
        frame_id: &str,
        document_generation: u32,
        destroyed_descendant_frame_ids: &[String],
    ) -> Result<(), BrowserBackendError> {
        let mut first_error = self
            .close_shared_worker_owners_for_document(context_id, frame_id, document_generation)
            .await
            .err();
        for descendant_frame_id in destroyed_descendant_frame_ids {
            if let Err(error) = self
                .close_shared_worker_owners_for_frame(context_id, descendant_frame_id)
                .await
            {
                first_error.get_or_insert(error);
            }
        }
        if let Err(error) = self.clear_page_message_port_routes_for_frame(frame_id) {
            first_error.get_or_insert(error);
        }
        for descendant_frame_id in destroyed_descendant_frame_ids {
            if let Err(error) = self.clear_page_message_port_routes_for_frame(descendant_frame_id) {
                first_error.get_or_insert(error);
            }
        }
        if let Err(error) = self.prune_page_message_port_routes().await {
            first_error.get_or_insert(error);
        }
        first_error.map_or(Ok(()), Err)
    }

    fn clear_page_message_port_routes(&self) -> Result<(), BrowserBackendError> {
        self.page_message_port_routes
            .lock()
            .map_err(|_| poisoned_lock_error(BackendOperation::Script, "page MessagePort route"))?
            .clear();
        let mut workers = self.shared_workers.lock().map_err(|_| {
            poisoned_lock_error(BackendOperation::Script, "SharedWorker coordinator")
        })?;
        workers.page_ports.clear();
        workers.registry.clear();
        Ok(())
    }

    async fn prune_page_message_port_routes(&self) -> Result<(), BrowserBackendError> {
        let routes = self
            .page_message_port_routes
            .lock()
            .map_err(|_| poisoned_lock_error(BackendOperation::Script, "page MessagePort route"))?
            .iter()
            .map(|(key, route)| (key.clone(), route.clone()))
            .collect::<Vec<_>>();
        let mut stale = BTreeSet::new();
        for (key, route) in routes {
            if self
                .frame_owner_identity(&route.frame_id)
                .await?
                .as_ref()
                .map(|identity| identity.0.as_str())
                != Some(route.context_id.as_str())
            {
                stale.insert(key);
            }
        }
        if stale.is_empty() {
            return Ok(());
        }
        self.page_message_port_routes
            .lock()
            .map_err(|_| poisoned_lock_error(BackendOperation::Script, "page MessagePort route"))?
            .retain(|key, _| !stale.contains(key));
        Ok(())
    }

    async fn page_post_message_target_allowed(
        &self,
        frame_id: &str,
        message: &NativePostMessageRequest,
    ) -> Result<bool, BrowserBackendError> {
        let Some(origin) = self.frame_origin(frame_id).await? else {
            return Ok(false);
        };
        native_message_target_origin_matches(
            &message.source_origin,
            &message.target_origin,
            &origin.serialized(),
        )
    }

    async fn deliver_post_message(
        &self,
        message: NativePostMessageRequest,
    ) -> Result<NativeQueuedBrowserEffects, BrowserBackendError> {
        if let Some(frame_id) = message.target_context_id.clone()
            && let Some(route) = self.frame_route(&frame_id)?
        {
            return self
                .deliver_post_message_to_frame(route, &frame_id, message)
                .await;
        }
        let Some((target_id, active)) = self.message_target(&message)? else {
            return Ok(NativeQueuedBrowserEffects::default());
        };
        let proxy_updates = self.window_proxy_updates(&target_id).await?;
        if active {
            let mut engine = self.lock_engine_raw(BackendOperation::Script).await?;
            engine
                .sync_window_proxies(&proxy_updates)
                .await
                .map_err(native_error)?;
            let target_origin = engine.snapshot().map_err(native_error)?.origin.serialized();
            if !native_message_target_origin_matches(
                &message.source_origin,
                &message.target_origin,
                &target_origin,
            )? {
                return Ok(NativeQueuedBrowserEffects::default());
            }
            engine
                .dispatch_post_message(
                    &message.source_context_id,
                    &message.source_origin,
                    &message.data,
                    &message.transfer_ports,
                    &message.object_urls,
                )
                .await
                .map_err(native_error)?;
            let (effects, window_name) = take_native_browser_effects(&mut engine)?;
            drop(engine);
            self.sync_target_name(&target_id, &window_name)?;
            self.register_page_message_port_routes(
                &message.source_context_id,
                &message.source_frame_id,
                &message.transfer_ports,
            )
            .await?;
            return Ok(effects);
        }
        let mut targets = self.lock_targets(BackendOperation::Script)?;
        let Some(parked) = targets.parked.get_mut(&target_id) else {
            return Ok(NativeQueuedBrowserEffects::default());
        };
        let mut parked_engine = lock_native_engine_owner(&parked.engine).await;
        parked_engine
            .sync_window_proxies(&proxy_updates)
            .await
            .map_err(native_error)?;
        let target_origin = parked_engine
            .snapshot()
            .map_err(native_error)?
            .origin
            .serialized();
        if !native_message_target_origin_matches(
            &message.source_origin,
            &message.target_origin,
            &target_origin,
        )? {
            return Ok(NativeQueuedBrowserEffects::default());
        }
        parked_engine
            .dispatch_post_message(
                &message.source_context_id,
                &message.source_origin,
                &message.data,
                &message.transfer_ports,
                &message.object_urls,
            )
            .await
            .map_err(native_error)?;
        let (effects, window_name) = take_native_browser_effects(&mut parked_engine)?;
        drop(parked_engine);
        drop(targets);
        self.sync_target_name(&target_id, &window_name)?;
        self.register_page_message_port_routes(
            &message.source_context_id,
            &message.source_frame_id,
            &message.transfer_ports,
        )
        .await?;
        Ok(effects)
    }

    async fn deliver_post_message_to_frame(
        &self,
        route: NativeFrameRoute,
        frame_id: &str,
        message: NativePostMessageRequest,
    ) -> Result<NativeQueuedBrowserEffects, BrowserBackendError> {
        let proxy_updates = self
            .window_proxy_updates(&message.source_context_id)
            .await?;
        let (runtime_effects, owner_id) = match route {
            NativeFrameRoute::ActiveSelected => {
                let mut engine = self.lock_engine_raw(BackendOperation::Script).await?;
                let result =
                    dispatch_post_message_to_native_frame(&mut engine, &message, &proxy_updates)
                        .await?;
                let owner_id = engine.config().context_id.clone();
                (result, owner_id)
            }
            NativeFrameRoute::ActiveParked => {
                let mut targets = self.lock_targets(BackendOperation::Script)?;
                let owner_id = targets.active_target_id.clone().ok_or_else(|| {
                    BrowserBackendError::SelectionFailed {
                        reason: "native frame owner target disappeared during message delivery"
                            .into(),
                    }
                })?;
                let frame = targets
                    .active_frames
                    .parked
                    .get_mut(frame_id)
                    .ok_or_else(|| BrowserBackendError::SelectionFailed {
                        reason: "native frame disappeared during message delivery".into(),
                    })?;
                let mut frame_engine = lock_native_engine_owner(&frame.engine).await;
                let result = dispatch_post_message_to_native_frame(
                    &mut frame_engine,
                    &message,
                    &proxy_updates,
                )
                .await?;
                (result, owner_id)
            }
            NativeFrameRoute::ParkedSelected { target_id } => {
                let mut targets = self.lock_targets(BackendOperation::Script)?;
                let target = targets.parked.get_mut(&target_id).ok_or_else(|| {
                    BrowserBackendError::SelectionFailed {
                        reason: "native frame owner target disappeared during message delivery"
                            .into(),
                    }
                })?;
                let mut target_engine = lock_native_engine_owner(&target.engine).await;
                let result = dispatch_post_message_to_native_frame(
                    &mut target_engine,
                    &message,
                    &proxy_updates,
                )
                .await?;
                (result, target_id)
            }
            NativeFrameRoute::ParkedParked { target_id } => {
                let mut targets = self.lock_targets(BackendOperation::Script)?;
                let target = targets.parked.get_mut(&target_id).ok_or_else(|| {
                    BrowserBackendError::SelectionFailed {
                        reason: "native frame owner target disappeared during message delivery"
                            .into(),
                    }
                })?;
                let frame = target.frames.parked.get_mut(frame_id).ok_or_else(|| {
                    BrowserBackendError::SelectionFailed {
                        reason: "native frame disappeared during message delivery".into(),
                    }
                })?;
                let mut frame_engine = lock_native_engine_owner(&frame.engine).await;
                let result = dispatch_post_message_to_native_frame(
                    &mut frame_engine,
                    &message,
                    &proxy_updates,
                )
                .await?;
                (result, target_id)
            }
        };
        self.sync_target_name(&owner_id, &runtime_effects.window_name)?;
        self.process_frame_event_effects(frame_id, runtime_effects.events)
            .await?;
        Box::pin(self.process_pending_frame_scripts(runtime_effects.frame_scripts)).await?;
        if self
            .page_post_message_target_allowed(frame_id, &message)
            .await?
        {
            self.register_page_message_port_routes(
                &message.source_context_id,
                &message.source_frame_id,
                &message.transfer_ports,
            )
            .await?;
        }
        Ok(runtime_effects.browser)
    }

    async fn is_shared_worker_page_port(
        &self,
        command: &NativePageMessagePortCommand,
    ) -> Result<bool, BrowserBackendError> {
        let route = self
            .shared_workers
            .lock()
            .map_err(|_| poisoned_lock_error(BackendOperation::Script, "SharedWorker coordinator"))?
            .page_ports
            .get(&command.bridge_key)
            .cloned();
        let Some(route) = route else {
            return Ok(false);
        };
        if route.context_id != command.source_context_id
            || route.frame_id != command.source_frame_id
        {
            return Ok(false);
        }
        if self
            .frame_owner_identity(&route.frame_id)
            .await?
            .as_ref()
            .is_none_or(|(context_id, generation)| {
                context_id != &route.context_id || *generation != route.document_generation
            })
        {
            self.shared_workers
                .lock()
                .map_err(|_| {
                    poisoned_lock_error(BackendOperation::Script, "SharedWorker coordinator")
                })?
                .page_ports
                .remove(&command.bridge_key);
            return Ok(false);
        }
        Ok(true)
    }

    async fn create_shared_worker_connection(
        &self,
        request: NativeSharedWorkerCreateRequest,
    ) -> Result<NativeQueuedBrowserEffects, BrowserBackendError> {
        validate_native_topology_id(&request.source_context_id)?;
        validate_native_topology_id(&request.source_frame_id)?;
        if request.document_generation == 0 {
            return Err(BrowserBackendError::InvalidConfiguration {
                field: "native SharedWorker owner Document generation".into(),
                reason: "must be positive".into(),
            });
        }
        let source_owner = self
            .engine_owner_for_frame(&request.source_frame_id, BackendOperation::Script)?
            .ok_or_else(|| BrowserBackendError::SelectionFailed {
                reason: format!(
                    "native SharedWorker source frame {} has no live owner",
                    request.source_frame_id
                ),
            })?;
        let current_source_owner = self
            .engine_owner_for_frame(&request.source_frame_id, BackendOperation::Script)?
            .ok_or_else(|| BrowserBackendError::SelectionFailed {
                reason: format!(
                    "native SharedWorker source frame {} no longer has a live owner",
                    request.source_frame_id
                ),
            })?;
        if !Arc::ptr_eq(&source_owner, &current_source_owner) {
            return Err(BrowserBackendError::SelectionFailed {
                reason: format!(
                    "native SharedWorker source frame {} changed owners before creation was accepted",
                    request.source_frame_id
                ),
            });
        }
        let (connection_id, page_route) = {
            let source_engine = lock_native_engine_owner(&source_owner).await;
            self.register_shared_worker_connection_with_owner_locked(&source_engine, &request)?
        };
        let bridge_key = request.transfer_port.bridge_key.clone();
        let command = NativeScriptCommand::SharedWorkerCreate {
            connection_id,
            href: request.href,
            name: request.name,
            worker_type: request.worker_type,
            credentials: request.credentials,
            extended_lifetime: request.extended_lifetime,
            referrer_policy: request.referrer_policy,
            constructor_storage_key: Some(NativeSharedWorkerStorageKey::for_document(
                &request.constructor_origin,
                &request.source_context_id,
                &request.source_frame_id,
                request.document_generation,
            )),
            transfer_port: request.transfer_port.clone(),
        };
        let mut coordinator = match self.shared_workers.lock() {
            Ok(coordinator) => coordinator,
            Err(_) => {
                let error =
                    poisoned_lock_error(BackendOperation::Script, "SharedWorker coordinator");
                self.rollback_shared_worker_route_registration(&bridge_key);
                return Err(error);
            }
        };
        let mut result = {
            let NativeSharedWorkerCoordinator {
                registry, loader, ..
            } = &mut *coordinator;
            registry
                .apply_commands(vec![command], loader, &request.owner_url)
                .await
        };
        if result.is_ok() {
            result = process_shared_worker_network_commands(&mut coordinator).await;
        }
        let cookie_changes = coordinator.remember_cookie_changes();
        let cookie_changes = match (result, cookie_changes) {
            (Err(error), _) => Err(error),
            (Ok(()), Err(error)) => Err(error),
            (Ok(()), Ok(changes)) => Ok(changes),
        };
        let early_effects = take_shared_worker_page_messages(&mut coordinator);
        let cookie_changes = match cookie_changes {
            Ok(changes) => changes,
            Err(error) => {
                drop(coordinator);
                self.close_shared_worker_bridges(vec![request.transfer_port.bridge_key.clone()])
                    .await?;
                return Err(native_error(error));
            }
        };
        let worker_messages = coordinator.registry.take_messages_for_worker(connection_id);
        let mut queued = NativeQueuedBrowserEffects::default();
        if !cookie_changes.is_empty() {
            queued
                .6
                .push(NativeWorkerCoordinatorEffect::SharedWorkerCookieChanges {
                    changes: cookie_changes,
                });
        }
        queued.6.extend(early_effects);
        if !worker_messages.is_empty() {
            queued
                .6
                .extend(worker_messages.into_iter().map(|mut message| {
                    message.worker_id = request.page_worker_id;
                    NativeWorkerCoordinatorEffect::SharedWorkerError {
                        route: page_route.clone(),
                        message,
                    }
                }));
            drop(coordinator);
            self.close_shared_worker_bridges(vec![bridge_key]).await?;
            return Ok(queued);
        }
        let Some(worker_id) = coordinator.registry.shared_worker_id_for_port(&bridge_key) else {
            drop(coordinator);
            self.close_shared_worker_bridges(vec![bridge_key]).await?;
            return Ok(queued);
        };

        drop(coordinator);
        let current_source_owner =
            match self.engine_owner_for_frame(&request.source_frame_id, BackendOperation::Script) {
                Ok(Some(owner)) if Arc::ptr_eq(&source_owner, &owner) => true,
                Ok(_) => false,
                Err(error) => {
                    self.close_shared_worker_bridges(vec![bridge_key.clone()])
                        .await?;
                    return Err(error);
                }
            };
        if !current_source_owner {
            self.close_shared_worker_bridges(vec![bridge_key.clone()])
                .await?;
            return Err(BrowserBackendError::SelectionFailed {
                reason: format!(
                    "native SharedWorker source frame {} changed owners before connection commit",
                    request.source_frame_id
                ),
            });
        }
        // Revalidate and publish the worker owner while holding the same source
        // owner lock. A navigation is therefore either before this commit and
        // rejected, or after it and handled by normal document teardown.
        let source_engine = lock_native_engine_owner(&source_owner).await;
        let source_generation = source_engine.document_generation().map_err(native_error);
        let source_context_matches = source_engine.config().context_id == request.source_context_id;
        let mut coordinator = match self.shared_workers.lock() {
            Ok(coordinator) => coordinator,
            Err(_) => {
                let error =
                    poisoned_lock_error(BackendOperation::Script, "SharedWorker coordinator");
                drop(source_engine);
                self.rollback_shared_worker_route_registration(&bridge_key);
                return Err(error);
            }
        };
        let result: Result<(), BrowserBackendError> = match source_generation {
            Ok(generation)
                if source_context_matches && generation == request.document_generation =>
            {
                coordinator
                    .registry
                    .add_shared_worker_owner(
                        worker_id,
                        request.source_context_id.clone(),
                        request.source_frame_id.clone(),
                        request.document_generation,
                    )
                    .map_err(native_error)
            }
            Ok(_) => Err(BrowserBackendError::SelectionFailed {
                reason: format!(
                    "native SharedWorker source owner {}:{} changed before connection commit",
                    request.source_context_id, request.source_frame_id
                ),
            }),
            Err(error) => Err(error),
        };
        if let Err(error) = result {
            drop(coordinator);
            drop(source_engine);
            self.close_shared_worker_bridges(vec![bridge_key]).await?;
            return Err(error);
        }
        let effects = take_shared_worker_page_messages(&mut coordinator);
        drop(coordinator);
        drop(source_engine);
        queued.6.extend(effects);
        Ok(queued)
    }

    async fn deliver_shared_worker_error(
        &self,
        route_info: NativeSharedWorkerPageRoute,
        message: NativeWorkerMessage,
    ) -> Result<NativeQueuedBrowserEffects, BrowserBackendError> {
        validate_native_topology_id(&route_info.context_id)?;
        validate_native_topology_id(&route_info.frame_id)?;
        if self
            .frame_owner_identity(&route_info.frame_id)
            .await?
            .as_ref()
            .is_none_or(|(context_id, generation)| {
                context_id != &route_info.context_id
                    || *generation != route_info.document_generation
            })
        {
            return Ok(NativeQueuedBrowserEffects::default());
        }
        let Some(route) = self.frame_route(&route_info.frame_id)? else {
            return Ok(NativeQueuedBrowserEffects::default());
        };
        let (runtime_effects, owner_id) = match route {
            NativeFrameRoute::ActiveSelected => {
                let mut engine = self.lock_engine_raw(BackendOperation::Script).await?;
                let runtime_effects =
                    dispatch_worker_messages_to_native_frame(&mut engine, &[message]).await?;
                let owner_id = engine.config().context_id.clone();
                (runtime_effects, owner_id)
            }
            NativeFrameRoute::ActiveParked => {
                let mut targets = self.lock_targets(BackendOperation::Script)?;
                let owner_id = targets.active_target_id.clone().ok_or_else(|| {
                    BrowserBackendError::SelectionFailed {
                        reason: "native SharedWorker error owner target disappeared".into(),
                    }
                })?;
                let frame = targets
                    .active_frames
                    .parked
                    .get_mut(&route_info.frame_id)
                    .ok_or_else(|| BrowserBackendError::SelectionFailed {
                        reason: "native SharedWorker error owner frame disappeared".into(),
                    })?;
                let mut frame_engine = lock_native_engine_owner(&frame.engine).await;
                let runtime_effects =
                    dispatch_worker_messages_to_native_frame(&mut frame_engine, &[message]).await?;
                (runtime_effects, owner_id)
            }
            NativeFrameRoute::ParkedSelected { target_id } => {
                let mut targets = self.lock_targets(BackendOperation::Script)?;
                let target = targets.parked.get_mut(&target_id).ok_or_else(|| {
                    BrowserBackendError::SelectionFailed {
                        reason: "native SharedWorker error owner target disappeared".into(),
                    }
                })?;
                let mut target_engine = lock_native_engine_owner(&target.engine).await;
                let runtime_effects =
                    dispatch_worker_messages_to_native_frame(&mut target_engine, &[message])
                        .await?;
                (runtime_effects, target_id)
            }
            NativeFrameRoute::ParkedParked { target_id } => {
                let mut targets = self.lock_targets(BackendOperation::Script)?;
                let target = targets.parked.get_mut(&target_id).ok_or_else(|| {
                    BrowserBackendError::SelectionFailed {
                        reason: "native SharedWorker error owner target disappeared".into(),
                    }
                })?;
                let frame = target
                    .frames
                    .parked
                    .get_mut(&route_info.frame_id)
                    .ok_or_else(|| BrowserBackendError::SelectionFailed {
                        reason: "native SharedWorker error owner frame disappeared".into(),
                    })?;
                let mut frame_engine = lock_native_engine_owner(&frame.engine).await;
                let runtime_effects =
                    dispatch_worker_messages_to_native_frame(&mut frame_engine, &[message]).await?;
                (runtime_effects, target_id)
            }
        };
        self.sync_target_name(&owner_id, &runtime_effects.window_name)?;
        self.process_frame_event_effects(&route_info.frame_id, runtime_effects.events)
            .await?;
        Box::pin(self.process_pending_frame_scripts(runtime_effects.frame_scripts)).await?;
        Ok(runtime_effects.browser)
    }

    async fn deliver_shared_worker_page_message_port(
        &self,
        command: NativePageMessagePortCommand,
    ) -> Result<NativeQueuedBrowserEffects, BrowserBackendError> {
        validate_page_message_port_command(&command).map_err(native_error)?;
        validate_native_topology_id(&command.source_context_id)?;
        validate_native_topology_id(&command.source_frame_id)?;
        let route = self
            .shared_workers
            .lock()
            .map_err(|_| poisoned_lock_error(BackendOperation::Script, "SharedWorker coordinator"))?
            .page_ports
            .get(&command.bridge_key)
            .cloned();
        let Some(route) = route else {
            return Ok(NativeQueuedBrowserEffects::default());
        };
        if route.context_id != command.source_context_id
            || route.frame_id != command.source_frame_id
            || self
                .frame_owner_identity(&route.frame_id)
                .await?
                .as_ref()
                .is_none_or(|(context_id, generation)| {
                    context_id != &route.context_id || *generation != route.document_generation
                })
        {
            return Ok(NativeQueuedBrowserEffects::default());
        }
        if !command.close {
            self.register_page_message_port_routes(
                &command.source_context_id,
                &command.source_frame_id,
                &command.transfer_ports,
            )
            .await?;
        }
        let bridge_key = command.bridge_key.clone();
        let mut coordinator = self.shared_workers.lock().map_err(|_| {
            poisoned_lock_error(BackendOperation::Script, "SharedWorker coordinator")
        })?;
        if command.close {
            coordinator.page_ports.remove(&bridge_key);
        } else {
            for transfer in &command.transfer_ports {
                coordinator.page_ports.insert(
                    transfer.bridge_key.clone(),
                    NativeSharedWorkerPageRoute {
                        context_id: route.context_id.clone(),
                        frame_id: route.frame_id.clone(),
                        document_generation: route.document_generation,
                    },
                );
            }
        }
        let worker_command = if command.close {
            NativeScriptCommand::MessagePortClose {
                bridge_key: command.bridge_key,
                worker_id: None,
            }
        } else {
            NativeScriptCommand::MessagePortPostMessage {
                bridge_key: command.bridge_key,
                data: command.data,
                worker_id: None,
                transfer_ports: command.transfer_ports,
                object_urls: command.object_urls,
            }
        };
        let result = {
            let NativeSharedWorkerCoordinator {
                registry, loader, ..
            } = &mut *coordinator;
            registry
                .apply_page_message_port_commands(vec![worker_command], loader)
                .await
        };
        let event_source_result = if result.is_ok() {
            process_shared_worker_network_commands(&mut coordinator).await
        } else {
            Ok(())
        };
        let cookie_capture = coordinator.remember_cookie_changes();
        let effects = take_shared_worker_page_messages(&mut coordinator);
        drop(coordinator);
        if command.close {
            self.remove_page_message_port_route(&bridge_key)?;
        }
        result.map_err(native_error)?;
        event_source_result.map_err(native_error)?;
        let cookie_changes = cookie_capture.map_err(native_error)?;
        let mut queued = NativeQueuedBrowserEffects::default();
        if !cookie_changes.is_empty() {
            queued
                .6
                .push(NativeWorkerCoordinatorEffect::SharedWorkerCookieChanges {
                    changes: cookie_changes,
                });
        }
        queued.6.extend(effects);
        Ok(queued)
    }

    async fn deliver_shared_worker_cookie_changes(
        &self,
        changes: Vec<NativeCookieChange>,
    ) -> Result<NativeQueuedBrowserEffects, BrowserBackendError> {
        self.deliver_cookie_changes(changes, false, "synchronize native SharedWorker cookies")
            .await
    }

    async fn deliver_page_cookie_changes(
        &self,
        changes: Vec<NativeCookieChange>,
    ) -> Result<NativeQueuedBrowserEffects, BrowserBackendError> {
        self.shared_workers
            .lock()
            .map_err(|_| poisoned_lock_error(BackendOperation::Script, "SharedWorker coordinator"))?
            .apply_page_cookie_changes(&changes)
            .map_err(native_error)?;
        self.deliver_cookie_changes(changes, true, "synchronize native page response cookies")
            .await
    }

    async fn deliver_cookie_changes(
        &self,
        changes: Vec<NativeCookieChange>,
        profile_already_written: bool,
        operation: &'static str,
    ) -> Result<NativeQueuedBrowserEffects, BrowserBackendError> {
        let engine_owners = {
            let targets = self.lock_targets(BackendOperation::Script)?;
            let mut owners = Vec::new();
            if targets.active_target_id.is_some() {
                let active_engine = self
                    .engine
                    .lock()
                    .map_err(|_| poisoned_lock_error(BackendOperation::Script, "engine"))?;
                owners.push(Arc::clone(&active_engine));
            }
            owners.extend(
                targets
                    .active_frames
                    .parked
                    .values()
                    .map(|frame| Arc::clone(&frame.engine)),
            );
            for target in targets.parked.values() {
                owners.push(Arc::clone(&target.engine));
                owners.extend(
                    target
                        .frames
                        .parked
                        .values()
                        .map(|frame| Arc::clone(&frame.engine)),
                );
            }
            owners
        };
        #[cfg(test)]
        let cookie_delivery_hook = self
            .cookie_changes_delivery_hook
            .lock()
            .expect("cookie delivery test hook must be available")
            .clone();
        let mut profile_written = profile_already_written;
        let mut live_contexts = 0usize;
        for owner in engine_owners {
            let mut target_engine = {
                #[cfg(test)]
                {
                    if let Some(hook) = cookie_delivery_hook.as_deref() {
                        lock_native_engine_owner_for_cookie_delivery_test(&owner, hook).await
                    } else {
                        lock_native_engine_owner(&owner).await
                    }
                }
                #[cfg(not(test))]
                {
                    lock_native_engine_owner(&owner).await
                }
            };
            apply_native_cookie_changes_to_live_engine(
                &mut target_engine,
                &changes,
                &mut profile_written,
            )
            .await
            .map_err(native_error)?;
            live_contexts += 1;
        }
        if live_contexts == 0 {
            return Err(BrowserBackendError::Lifecycle {
                operation: operation.into(),
                state: "no-live-context".into(),
                reason: "accepted cookie changes have no live context recipient".into(),
            });
        }
        if !profile_written {
            return Err(BrowserBackendError::Lifecycle {
                operation: operation.into(),
                state: "no-live-context".into(),
                reason: "accepted cookie changes have no live profile writer".into(),
            });
        }
        Ok(NativeQueuedBrowserEffects::default())
    }

    async fn deliver_page_message_port(
        &self,
        command: NativePageMessagePortCommand,
    ) -> Result<NativeQueuedBrowserEffects, BrowserBackendError> {
        validate_page_message_port_command(&command).map_err(native_error)?;
        validate_native_topology_id(&command.source_context_id)?;
        validate_native_topology_id(&command.source_frame_id)?;
        let Some(route_info) = self.page_message_port_route(&command.bridge_key).await? else {
            return Ok(NativeQueuedBrowserEffects::default());
        };
        #[cfg(test)]
        self.pause_page_message_port_delivery_for_test().await;
        let Some(route) = self.frame_route(&route_info.frame_id)? else {
            return Ok(NativeQueuedBrowserEffects::default());
        };
        let (runtime_effects, owner_id) = match route {
            NativeFrameRoute::ActiveSelected => {
                let mut engine = self.lock_engine_raw(BackendOperation::Script).await?;
                let result =
                    dispatch_page_message_port_to_native_frame(&mut engine, &command).await?;
                let owner_id = engine.config().context_id.clone();
                (result, owner_id)
            }
            NativeFrameRoute::ActiveParked => {
                let (frame_owner, owner_id) = {
                    let targets = self.lock_targets(BackendOperation::Script)?;
                    let owner_id = targets.active_target_id.clone().ok_or_else(|| {
                        BrowserBackendError::SelectionFailed {
                            reason: "native MessagePort owner target disappeared during delivery"
                                .into(),
                        }
                    })?;
                    let frame_owner = targets
                        .active_frames
                        .parked
                        .get(&route_info.frame_id)
                        .map(|frame| Arc::clone(&frame.engine))
                        .ok_or_else(|| BrowserBackendError::SelectionFailed {
                            reason: "native MessagePort owner frame disappeared during delivery"
                                .into(),
                        })?;
                    (frame_owner, owner_id)
                };
                let mut frame_engine = lock_native_engine_owner(&frame_owner).await;
                if owner_id != route_info.context_id || frame_engine.config().context_id != owner_id
                {
                    return Err(BrowserBackendError::SelectionFailed {
                        reason: "native MessagePort owner changed during delivery".into(),
                    });
                }
                let result =
                    dispatch_page_message_port_to_native_frame(&mut frame_engine, &command).await?;
                (result, owner_id)
            }
            NativeFrameRoute::ParkedSelected { target_id } => {
                let target_owner = {
                    let targets = self.lock_targets(BackendOperation::Script)?;
                    targets
                        .parked
                        .get(&target_id)
                        .map(|target| Arc::clone(&target.engine))
                        .ok_or_else(|| BrowserBackendError::SelectionFailed {
                            reason: "native MessagePort owner target disappeared during delivery"
                                .into(),
                        })?
                };
                let mut target_engine = lock_native_engine_owner(&target_owner).await;
                if target_id != route_info.context_id
                    || target_engine.config().context_id != target_id
                {
                    return Err(BrowserBackendError::SelectionFailed {
                        reason: "native MessagePort owner changed during delivery".into(),
                    });
                }
                let result =
                    dispatch_page_message_port_to_native_frame(&mut target_engine, &command)
                        .await?;
                (result, target_id)
            }
            NativeFrameRoute::ParkedParked { target_id } => {
                let (frame_owner, owner_id) = {
                    let targets = self.lock_targets(BackendOperation::Script)?;
                    let target = targets.parked.get(&target_id).ok_or_else(|| {
                        BrowserBackendError::SelectionFailed {
                            reason: "native MessagePort owner target disappeared during delivery"
                                .into(),
                        }
                    })?;
                    let frame_owner = target
                        .frames
                        .parked
                        .get(&route_info.frame_id)
                        .map(|frame| Arc::clone(&frame.engine))
                        .ok_or_else(|| BrowserBackendError::SelectionFailed {
                            reason: "native MessagePort owner frame disappeared during delivery"
                                .into(),
                        })?;
                    (frame_owner, target_id)
                };
                let mut frame_engine = lock_native_engine_owner(&frame_owner).await;
                if owner_id != route_info.context_id || frame_engine.config().context_id != owner_id
                {
                    return Err(BrowserBackendError::SelectionFailed {
                        reason: "native MessagePort owner changed during delivery".into(),
                    });
                }
                let result =
                    dispatch_page_message_port_to_native_frame(&mut frame_engine, &command).await?;
                (result, owner_id)
            }
        };
        self.sync_target_name(&owner_id, &runtime_effects.window_name)?;
        self.process_frame_event_effects(&route_info.frame_id, runtime_effects.events)
            .await?;
        Box::pin(self.process_pending_frame_scripts(runtime_effects.frame_scripts)).await?;
        if command.close {
            self.remove_page_message_port_route(&command.bridge_key)?;
            self.shared_workers
                .lock()
                .map_err(|_| {
                    poisoned_lock_error(BackendOperation::Script, "SharedWorker coordinator")
                })?
                .page_ports
                .remove(&command.bridge_key);
        } else {
            self.register_page_message_port_routes(
                &command.source_context_id,
                &command.source_frame_id,
                &command.transfer_ports,
            )
            .await?;
        }
        Ok(runtime_effects.browser)
    }

    #[cfg(test)]
    async fn pause_page_message_port_delivery_for_test(&self) {
        let hook = self
            .page_message_port_delivery_hook
            .lock()
            .expect("page MessagePort delivery test hook must be available")
            .clone();
        if let Some(hook) = hook {
            hook.route_resolved.notify_one();
            hook.resume.notified().await;
        }
    }

    async fn navigate_active_frame_request(
        &self,
        url: &str,
        proxy_updates: &[NativeWindowProxyUpdate],
    ) -> Result<BackendResponse, BrowserBackendError> {
        let cancellation = self.active_navigation_cancellation()?;
        let (
            owner_id,
            frame_id,
            lifecycle,
            runtime,
            document_replaced,
            outgoing_document_generation,
            destroyed_descendant_frame_ids,
        ) = {
            let mut targets = self.lock_targets(BackendOperation::Navigate)?;
            let mut engine = self.lock_engine_raw(BackendOperation::Navigate).await?;
            let owner_id =
                targets
                    .active_target_id
                    .clone()
                    .ok_or_else(|| BrowserBackendError::Lifecycle {
                        operation: "navigate".into(),
                        state: "no-target-selected".into(),
                        reason: "select an available native page target before navigating".into(),
                    })?;
            let frame_id = targets.active_frames.active_frame_id.clone();
            let destroyed_descendant_frame_ids = targets.active_frames.descendant_ids(&frame_id);
            engine
                .sync_window_proxies(proxy_updates)
                .await
                .map_err(native_error)?;
            if cancellation
                .as_ref()
                .is_some_and(NativeNavigationCancellation::is_cancelled)
            {
                return Err(native_error(NativeEngineError::NavigationCancelled));
            }
            let initial_generation = engine.document_generation().map_err(native_error)?;
            let requires_document_lifecycle = engine.navigation_requires_document_lifecycle(url);
            let replacement_sandboxed_modals = if requires_document_lifecycle {
                native_frame_sandboxed_modals_for_replacement(
                    &targets.active_frames,
                    &engine,
                    &frame_id,
                )
                .await?
            } else {
                targets.active_frames.active_sandboxed_modals
            };
            let lifecycle = if requires_document_lifecycle {
                let sandboxed_modals = targets.active_frames.active_sandboxed_modals;
                dispatch_native_frame_tree_lifecycle(
                    &mut engine,
                    &mut targets.active_frames,
                    &frame_id,
                    sandboxed_modals,
                    cancellation.as_ref(),
                )
                .await?
            } else {
                NativeFrameLifecycleResult {
                    allowed: true,
                    cancelled: false,
                    navigation: None,
                    effects: Vec::new(),
                }
            };
            let mut runtime = NativeFrameRuntimeEffects {
                browser: NativeQueuedBrowserEffects::default(),
                frame_scripts: Vec::new(),
                events: Vec::new(),
                window_name: engine.config().window_name.clone(),
            };
            let mut document_replaced = false;
            if lifecycle.allowed {
                let previous_revision = engine.revision();
                let navigation = lifecycle
                    .navigation
                    .clone()
                    .unwrap_or_else(|| NativeNavigationRequest::get(url));
                Box::pin(engine.navigate_request_async_after_lifecycle(
                    navigation,
                    0,
                    cancellation,
                ))
                .await
                .map_err(native_error)?;
                runtime = take_native_frame_runtime_effects(&mut engine, previous_revision)?;
                document_replaced =
                    engine.document_generation().map_err(native_error)? != initial_generation;
                if document_replaced {
                    targets.active_frames.active_sandboxed_modals = replacement_sandboxed_modals;
                }
            }
            (
                owner_id,
                frame_id,
                lifecycle,
                runtime,
                document_replaced,
                initial_generation,
                destroyed_descendant_frame_ids,
            )
        };

        let lifecycle_browser = self
            .process_native_frame_lifecycle_effects(&owner_id, lifecycle.effects)
            .await?;
        self.process_pending_browser_effects((
            lifecycle_browser.0,
            lifecycle_browser.1,
            lifecycle_browser.2,
            lifecycle_browser.3,
            lifecycle_browser.4,
            lifecycle_browser.5,
            lifecycle_browser.6,
        ))
        .await?;
        if document_replaced {
            self.teardown_replaced_document(
                &owner_id,
                &frame_id,
                outgoing_document_generation,
                &destroyed_descendant_frame_ids,
            )
            .await?;
            let mut targets = self.lock_targets(BackendOperation::Navigate)?;
            close_native_frame_descendants(&mut targets.active_frames, &frame_id).await?;
            targets.active_frames.discovered_generation = None;
        }
        let lifecycle_cancelled = lifecycle.cancelled;
        self.sync_target_name(&owner_id, &runtime.window_name)?;
        self.process_frame_event_effects(&frame_id, runtime.events)
            .await?;
        Box::pin(self.process_pending_frame_scripts(runtime.frame_scripts)).await?;
        let browser = runtime.browser;
        self.process_pending_browser_effects((
            browser.0, browser.1, browser.2, browser.3, browser.4, browser.5, browser.6,
        ))
        .await?;
        self.synchronize_native_service_worker_clients().await?;
        if lifecycle_cancelled {
            return Err(native_error(NativeEngineError::NavigationCancelled));
        }
        let snapshot = self
            .lock_engine(BackendOperation::Navigate)
            .await?
            .snapshot()
            .map_err(native_error)?;
        Ok(BackendResponse::Navigation(NavigationResult {
            url: snapshot.url,
            revision: snapshot.revision,
        }))
    }

    async fn navigate_frame_target(
        &self,
        route: NativeFrameRoute,
        frame_id: &str,
        source_context_id: &str,
        navigation: &NativeNavigationRequest,
    ) -> Result<NativeQueuedBrowserEffects, BrowserBackendError> {
        let proxy_updates = self.window_proxy_updates(source_context_id).await?;
        let cleanup_route = route.clone();
        let (navigation_result, owner_id) = match route {
            NativeFrameRoute::ActiveSelected => {
                let mut targets = self.lock_targets(BackendOperation::Navigate)?;
                let mut engine = self.lock_engine_raw(BackendOperation::Navigate).await?;
                let sandboxed_modals = targets.active_frames.active_sandboxed_modals;
                let replacement_sandboxed_modals =
                    if engine.navigation_requires_document_lifecycle(&navigation.url) {
                        native_frame_sandboxed_modals_for_replacement(
                            &targets.active_frames,
                            &engine,
                            frame_id,
                        )
                        .await?
                    } else {
                        sandboxed_modals
                    };
                let result = navigate_native_frame(
                    &mut engine,
                    navigation,
                    &proxy_updates,
                    &mut targets.active_frames,
                    frame_id,
                    sandboxed_modals,
                    replacement_sandboxed_modals,
                )
                .await?;
                if result.document_replaced {
                    targets.active_frames.active_sandboxed_modals =
                        result.replacement_sandboxed_modals;
                }
                let owner_id = engine.config().context_id.clone();
                (result, owner_id)
            }
            NativeFrameRoute::ActiveParked => {
                let mut targets = self.lock_targets(BackendOperation::Navigate)?;
                let owner_id = targets.active_target_id.clone().ok_or_else(|| {
                    BrowserBackendError::SelectionFailed {
                        reason: "native frame owner target disappeared during navigation".into(),
                    }
                })?;
                let mut active_engine = self.lock_engine_raw(BackendOperation::Navigate).await?;
                let replacement_sandboxed_modals =
                    if active_engine.navigation_requires_document_lifecycle(&navigation.url) {
                        native_frame_sandboxed_modals_for_replacement(
                            &targets.active_frames,
                            &active_engine,
                            frame_id,
                        )
                        .await?
                    } else {
                        targets
                            .active_frames
                            .parked
                            .get(frame_id)
                            .map(|frame| frame.sandboxed_modals)
                            .ok_or_else(|| BrowserBackendError::SelectionFailed {
                                reason: "native frame disappeared during navigation".into(),
                            })?
                    };
                if targets
                    .active_frames
                    .is_descendant(&targets.active_frames.active_frame_id, frame_id)
                {
                    let previous_selection = activate_parked_frame_for_navigation(
                        &mut targets.active_frames,
                        &mut active_engine,
                        frame_id,
                    )
                    .await?;
                    let sandboxed_modals = targets.active_frames.active_sandboxed_modals;
                    let result = navigate_native_frame(
                        &mut active_engine,
                        navigation,
                        &proxy_updates,
                        &mut targets.active_frames,
                        frame_id,
                        sandboxed_modals,
                        replacement_sandboxed_modals,
                    )
                    .await;
                    let restore_selection = match &result {
                        Ok(result) => !result.document_replaced,
                        Err(_) => true,
                    };
                    if restore_selection {
                        restore_previous_frame_selection(
                            &mut targets.active_frames,
                            &mut active_engine,
                            previous_selection,
                        )
                        .await?;
                    } else {
                        targets.active_frames.active_sandboxed_modals =
                            replacement_sandboxed_modals;
                    }
                    (result?, owner_id)
                } else {
                    let mut frame =
                        targets
                            .active_frames
                            .parked
                            .remove(frame_id)
                            .ok_or_else(|| BrowserBackendError::SelectionFailed {
                                reason: "native frame disappeared during navigation".into(),
                            })?;
                    let mut frame_engine = lock_native_engine_owner(&frame.engine).await;
                    let result = navigate_native_frame(
                        &mut frame_engine,
                        navigation,
                        &proxy_updates,
                        &mut targets.active_frames,
                        frame_id,
                        frame.sandboxed_modals,
                        replacement_sandboxed_modals,
                    )
                    .await;
                    if let Ok(result) = &result
                        && result.document_replaced
                    {
                        frame.sandboxed_modals = result.replacement_sandboxed_modals;
                    }
                    targets
                        .active_frames
                        .parked
                        .insert(frame_id.to_owned(), frame);
                    (result?, owner_id)
                }
            }
            NativeFrameRoute::ParkedSelected { target_id } => {
                let mut targets = self.lock_targets(BackendOperation::Navigate)?;
                let target = targets.parked.get_mut(&target_id).ok_or_else(|| {
                    BrowserBackendError::SelectionFailed {
                        reason: "native frame owner target disappeared during navigation".into(),
                    }
                })?;
                let mut target_engine = lock_native_engine_owner(&target.engine).await;
                let sandboxed_modals = target.frames.active_sandboxed_modals;
                let replacement_sandboxed_modals =
                    if target_engine.navigation_requires_document_lifecycle(&navigation.url) {
                        native_frame_sandboxed_modals_for_replacement(
                            &target.frames,
                            &target_engine,
                            frame_id,
                        )
                        .await?
                    } else {
                        sandboxed_modals
                    };
                let result = navigate_native_frame(
                    &mut target_engine,
                    navigation,
                    &proxy_updates,
                    &mut target.frames,
                    frame_id,
                    sandboxed_modals,
                    replacement_sandboxed_modals,
                )
                .await?;
                if result.document_replaced {
                    target.frames.active_sandboxed_modals = result.replacement_sandboxed_modals;
                }
                (result, target_id)
            }
            NativeFrameRoute::ParkedParked { target_id } => {
                let mut targets = self.lock_targets(BackendOperation::Navigate)?;
                let target = targets.parked.get_mut(&target_id).ok_or_else(|| {
                    BrowserBackendError::SelectionFailed {
                        reason: "native frame owner target disappeared during navigation".into(),
                    }
                })?;
                let mut target_engine = lock_native_engine_owner(&target.engine).await;
                let replacement_sandboxed_modals =
                    if target_engine.navigation_requires_document_lifecycle(&navigation.url) {
                        native_frame_sandboxed_modals_for_replacement(
                            &target.frames,
                            &target_engine,
                            frame_id,
                        )
                        .await?
                    } else {
                        target
                            .frames
                            .parked
                            .get(frame_id)
                            .map(|frame| frame.sandboxed_modals)
                            .ok_or_else(|| BrowserBackendError::SelectionFailed {
                                reason: "native frame disappeared during navigation".into(),
                            })?
                    };
                let result = if target
                    .frames
                    .is_descendant(&target.frames.active_frame_id, frame_id)
                {
                    let previous_selection = activate_parked_frame_for_navigation(
                        &mut target.frames,
                        &mut target_engine,
                        frame_id,
                    )
                    .await?;
                    let sandboxed_modals = target.frames.active_sandboxed_modals;
                    let result = navigate_native_frame(
                        &mut target_engine,
                        navigation,
                        &proxy_updates,
                        &mut target.frames,
                        frame_id,
                        sandboxed_modals,
                        replacement_sandboxed_modals,
                    )
                    .await;
                    let restore_selection = match &result {
                        Ok(result) => !result.document_replaced,
                        Err(_) => true,
                    };
                    if restore_selection {
                        restore_previous_frame_selection(
                            &mut target.frames,
                            &mut target_engine,
                            previous_selection,
                        )
                        .await?;
                    } else {
                        target.frames.active_sandboxed_modals = replacement_sandboxed_modals;
                    }
                    result?
                } else {
                    let mut frame = target.frames.parked.remove(frame_id).ok_or_else(|| {
                        BrowserBackendError::SelectionFailed {
                            reason: "native frame disappeared during navigation".into(),
                        }
                    })?;
                    let mut frame_engine = lock_native_engine_owner(&frame.engine).await;
                    let result = navigate_native_frame(
                        &mut frame_engine,
                        navigation,
                        &proxy_updates,
                        &mut target.frames,
                        frame_id,
                        frame.sandboxed_modals,
                        replacement_sandboxed_modals,
                    )
                    .await;
                    if let Ok(result) = &result
                        && result.document_replaced
                    {
                        frame.sandboxed_modals = result.replacement_sandboxed_modals;
                    }
                    target.frames.parked.insert(frame_id.to_owned(), frame);
                    result?
                };
                (result, target_id)
            }
        };
        let lifecycle_browser = self
            .process_native_frame_lifecycle_effects(&owner_id, navigation_result.lifecycle.effects)
            .await?;
        self.process_pending_browser_effects((
            lifecycle_browser.0,
            lifecycle_browser.1,
            lifecycle_browser.2,
            lifecycle_browser.3,
            lifecycle_browser.4,
            lifecycle_browser.5,
            lifecycle_browser.6,
        ))
        .await?;

        if navigation_result.document_replaced {
            self.teardown_replaced_document(
                &owner_id,
                frame_id,
                navigation_result.outgoing_document_generation,
                &navigation_result.destroyed_descendant_frame_ids,
            )
            .await?;
            match cleanup_route {
                NativeFrameRoute::ActiveSelected => {
                    let mut targets = self.lock_targets(BackendOperation::Navigate)?;
                    close_native_frame_descendants(&mut targets.active_frames, frame_id).await?;
                    targets.active_frames.discovered_generation = None;
                }
                NativeFrameRoute::ActiveParked => {
                    let mut targets = self.lock_targets(BackendOperation::Navigate)?;
                    if targets
                        .active_frames
                        .is_descendant(&targets.active_frames.active_frame_id, frame_id)
                    {
                        let mut engine = self.lock_engine_raw(BackendOperation::Navigate).await?;
                        activate_navigated_frame_if_ancestor(
                            &mut targets.active_frames,
                            &mut engine,
                            frame_id,
                        )
                        .await?;
                    } else {
                        close_native_frame_descendants(&mut targets.active_frames, frame_id)
                            .await?;
                    }
                }
                NativeFrameRoute::ParkedSelected { target_id } => {
                    let mut targets = self.lock_targets(BackendOperation::Navigate)?;
                    let target = targets.parked.get_mut(&target_id).ok_or_else(|| {
                        BrowserBackendError::SelectionFailed {
                            reason: "native frame owner target disappeared after navigation".into(),
                        }
                    })?;
                    close_native_frame_descendants(&mut target.frames, frame_id).await?;
                    target.frames.discovered_generation = None;
                }
                NativeFrameRoute::ParkedParked { target_id } => {
                    let mut targets = self.lock_targets(BackendOperation::Navigate)?;
                    let target = targets.parked.get_mut(&target_id).ok_or_else(|| {
                        BrowserBackendError::SelectionFailed {
                            reason: "native frame owner target disappeared after navigation".into(),
                        }
                    })?;
                    if target
                        .frames
                        .is_descendant(&target.frames.active_frame_id, frame_id)
                    {
                        let mut target_engine = lock_native_engine_owner(&target.engine).await;
                        activate_navigated_frame_if_ancestor(
                            &mut target.frames,
                            &mut target_engine,
                            frame_id,
                        )
                        .await?;
                    } else {
                        close_native_frame_descendants(&mut target.frames, frame_id).await?;
                    }
                }
            }
        }
        self.sync_target_name(&owner_id, &navigation_result.runtime.window_name)?;
        self.process_frame_event_effects(frame_id, navigation_result.runtime.events)
            .await?;
        Box::pin(self.process_pending_frame_scripts(navigation_result.runtime.frame_scripts))
            .await?;
        Ok(navigation_result.runtime.browser)
    }

    async fn navigate_named_target(
        &self,
        target_id: &str,
        active: bool,
        navigation: &NativeNavigationRequest,
    ) -> Result<
        (
            PageTargetInfo,
            Vec<NativePopupRequest>,
            Vec<NativePostMessageRequest>,
            Vec<NativeWindowCloseRequest>,
            Vec<NativeWindowNavigationRequest>,
            Vec<NativeServiceWorkerOpenWindowRequest>,
            Vec<NativeServiceWorkerClientMessage>,
            Vec<NativeWorkerCoordinatorEffect>,
        ),
        BrowserBackendError,
    > {
        let proxy_updates = self.window_proxy_updates(target_id).await?;
        if active {
            let (target, owner_id, frame_id, navigation_result) = {
                let mut targets = self.lock_targets(BackendOperation::Navigate)?;
                let opener_id = targets.active_opener_id.clone();
                let mut engine = self.lock_engine_raw(BackendOperation::Navigate).await?;
                let frame_id = targets.active_frames.active_frame_id.clone();
                let sandboxed_modals = targets.active_frames.active_sandboxed_modals;
                let replacement_sandboxed_modals =
                    if engine.navigation_requires_document_lifecycle(&navigation.url) {
                        native_frame_sandboxed_modals_for_replacement(
                            &targets.active_frames,
                            &engine,
                            &frame_id,
                        )
                        .await?
                    } else {
                        sandboxed_modals
                    };
                let navigation_result = navigate_native_frame(
                    &mut engine,
                    navigation,
                    &proxy_updates,
                    &mut targets.active_frames,
                    &frame_id,
                    sandboxed_modals,
                    replacement_sandboxed_modals,
                )
                .await?;
                if navigation_result.document_replaced {
                    targets.active_frames.active_sandboxed_modals =
                        navigation_result.replacement_sandboxed_modals;
                }
                let target = project_native_target(&engine, target_id, opener_id, true)?;
                (target, target_id.to_owned(), frame_id, navigation_result)
            };
            let lifecycle_browser = self
                .process_native_frame_lifecycle_effects(
                    &owner_id,
                    navigation_result.lifecycle.effects,
                )
                .await?;
            Box::pin(self.process_pending_browser_effects((
                lifecycle_browser.0,
                lifecycle_browser.1,
                lifecycle_browser.2,
                lifecycle_browser.3,
                lifecycle_browser.4,
                lifecycle_browser.5,
                lifecycle_browser.6,
            )))
            .await?;
            if navigation_result.document_replaced {
                self.close_shared_worker_owners_for_context(&owner_id)
                    .await?;
                let mut targets = self.lock_targets(BackendOperation::Navigate)?;
                close_parked_frames(&mut targets.active_frames).await?;
                targets.active_frames = NativeFrameState::new(target_id);
                targets.active_name = native_window_name(&navigation_result.runtime.window_name);
            }
            self.sync_target_name(&owner_id, &navigation_result.runtime.window_name)?;
            self.process_frame_event_effects(&frame_id, navigation_result.runtime.events)
                .await?;
            Box::pin(self.process_pending_frame_scripts(navigation_result.runtime.frame_scripts))
                .await?;
            let browser = navigation_result.runtime.browser;
            Ok((
                target, browser.0, browser.1, browser.2, browser.3, browser.4, browser.5, browser.6,
            ))
        } else {
            let (target, frame_id, navigation_result) = {
                let mut targets = self.lock_targets(BackendOperation::Navigate)?;
                let parked = targets.parked.remove(target_id).ok_or_else(|| {
                    BrowserBackendError::SelectionFailed {
                        reason: "named native popup target disappeared before navigation".into(),
                    }
                })?;
                let NativeParkedTarget {
                    engine: parked_engine,
                    opener_id,
                    name: _previous_name,
                    mut frames,
                } = parked;
                let mut engine = lock_native_engine_owner(&parked_engine).await;
                let frame_id = frames.active_frame_id.clone();
                let sandboxed_modals = frames.active_sandboxed_modals;
                let replacement_sandboxed_modals =
                    if engine.navigation_requires_document_lifecycle(&navigation.url) {
                        native_frame_sandboxed_modals_for_replacement(&frames, &engine, &frame_id)
                            .await?
                    } else {
                        sandboxed_modals
                    };
                let navigation_result = navigate_native_frame(
                    &mut engine,
                    navigation,
                    &proxy_updates,
                    &mut frames,
                    &frame_id,
                    sandboxed_modals,
                    replacement_sandboxed_modals,
                )
                .await;
                let navigation_result = match navigation_result {
                    Ok(result) => result,
                    Err(error) => {
                        targets.parked.insert(
                            target_id.to_owned(),
                            NativeParkedTarget {
                                name: native_window_name(&engine.config().window_name),
                                engine: parked_engine,
                                opener_id,
                                frames,
                            },
                        );
                        return Err(error);
                    }
                };
                if navigation_result.document_replaced {
                    frames.active_sandboxed_modals = navigation_result.replacement_sandboxed_modals;
                }
                let target = project_native_target(&engine, target_id, opener_id.clone(), false)?;
                let window_name = engine.config().window_name.clone();
                targets.parked.insert(
                    target_id.to_owned(),
                    NativeParkedTarget {
                        engine: parked_engine,
                        opener_id,
                        frames,
                        name: native_window_name(&window_name),
                    },
                );
                (target, frame_id, navigation_result)
            };
            let lifecycle_browser = self
                .process_native_frame_lifecycle_effects(
                    target_id,
                    navigation_result.lifecycle.effects,
                )
                .await?;
            Box::pin(self.process_pending_browser_effects((
                lifecycle_browser.0,
                lifecycle_browser.1,
                lifecycle_browser.2,
                lifecycle_browser.3,
                lifecycle_browser.4,
                lifecycle_browser.5,
                lifecycle_browser.6,
            )))
            .await?;
            if navigation_result.document_replaced {
                self.close_shared_worker_owners_for_context(target_id)
                    .await?;
                let mut targets = self.lock_targets(BackendOperation::Navigate)?;
                let mut parked = targets.parked.remove(target_id).ok_or_else(|| {
                    BrowserBackendError::SelectionFailed {
                        reason: "named native popup target disappeared after navigation".into(),
                    }
                })?;
                close_parked_frames(&mut parked.frames).await?;
                parked.frames = NativeFrameState::new(target_id);
                parked.name = native_window_name(&navigation_result.runtime.window_name);
                targets.parked.insert(target_id.to_owned(), parked);
            }
            self.sync_target_name(target_id, &navigation_result.runtime.window_name)?;
            self.process_frame_event_effects(&frame_id, navigation_result.runtime.events)
                .await?;
            Box::pin(self.process_pending_frame_scripts(navigation_result.runtime.frame_scripts))
                .await?;
            let browser = navigation_result.runtime.browser;
            Ok((
                target, browser.0, browser.1, browser.2, browser.3, browser.4, browser.5, browser.6,
            ))
        }
    }

    /// Close one target and release its worker, storage lease, and document
    /// owner. Closing the selected target deliberately leaves no implicit
    /// selection, even when parked targets remain available.
    pub async fn close_target(&self, target_id: &str) -> Result<(), BrowserBackendError> {
        validate_native_topology_id(target_id)?;
        let mut frames = {
            let mut targets = self.lock_targets(BackendOperation::Close)?;
            if targets.active_target_id.as_deref() == Some(target_id) {
                let mut engine = self.lock_engine_raw(BackendOperation::Close).await?;
                let closed_url = engine.context().map_err(native_error)?.url;
                let closed_name = targets.active_name.clone().unwrap_or_default();
                engine.close_async().await.map_err(native_error)?;
                let frames =
                    std::mem::replace(&mut targets.active_frames, NativeFrameState::empty());
                targets.active_target_id = None;
                targets.active_opener_id = None;
                targets.active_name = None;
                targets.remember_closed_target(target_id.to_owned(), closed_url, closed_name);
                frames
            } else {
                let Some(parked) = targets.parked.remove(target_id) else {
                    return Err(BrowserBackendError::SelectionFailed {
                        reason:
                            "native page target was not found; call listTargets to refresh topology"
                                .into(),
                    });
                };
                let mut parked_engine = lock_native_engine_owner(&parked.engine).await;
                let closed_url = parked_engine.context().map_err(native_error)?.url;
                let closed_name = parked.name.clone().unwrap_or_default();
                if let Err(error) = parked_engine.close_async().await {
                    targets.parked.insert(target_id.to_owned(), parked);
                    return Err(native_error(error));
                }
                drop(parked_engine);
                targets.remember_closed_target(target_id.to_owned(), closed_url, closed_name);
                parked.frames
            }
        };
        let worker_close_result = self.close_shared_worker_owners_for_context(target_id).await;
        let frames_close_result = close_parked_frames(&mut frames).await;
        worker_close_result?;
        frames_close_result
    }

    async fn close_all(&self) -> Result<(), BrowserBackendError> {
        let (active_error, active_frames, parked) = {
            let mut targets = self.lock_targets(BackendOperation::Close)?;
            let mut active_engine = self.lock_engine_raw(BackendOperation::Close).await?;
            let active_error = if targets.active_target_id.is_some()
                && active_engine.lifecycle() == super::native_engine::NativeLifecycleState::Running
            {
                active_engine.close_async().await.err().map(native_error)
            } else {
                None
            };
            let active_frames =
                std::mem::replace(&mut targets.active_frames, NativeFrameState::empty());
            targets.active_target_id = None;
            targets.active_opener_id = None;
            targets.active_name = None;
            targets.window_handles.clear();
            (
                active_error,
                active_frames,
                std::mem::take(&mut targets.parked),
            )
        };
        self.clear_page_message_port_routes()?;

        let mut first_error = active_error;
        let mut active_frames = active_frames;
        if let Err(error) = close_parked_frames(&mut active_frames).await {
            first_error.get_or_insert(error);
        }
        for (_, mut parked) in parked {
            let mut parked_engine = lock_native_engine_owner(&parked.engine).await;
            if parked_engine.lifecycle() == super::native_engine::NativeLifecycleState::Running
                && let Err(error) = parked_engine.close_async().await.map_err(native_error)
                && first_error.is_none()
            {
                first_error = Some(error);
            }
            drop(parked_engine);
            if let Err(error) = close_parked_frames(&mut parked.frames).await
                && first_error.is_none()
            {
                first_error = Some(error);
            }
        }
        first_error.map_or(Ok(()), Err)
    }

    pub async fn select_frame(&self, frame_id: &str) -> Result<FrameInfo, BrowserBackendError> {
        validate_native_topology_id(frame_id)?;
        self.list_frames()
            .await?
            .into_iter()
            .find(|frame| frame.id == frame_id)
            .ok_or_else(|| BrowserBackendError::SelectionFailed {
                reason: "native frame was not found; call listFrames to refresh topology".into(),
            })?;
        let mut targets = self.lock_targets(BackendOperation::Contexts)?;
        if targets.active_frames.active_frame_id == frame_id {
            targets.active_frames.focused_frame_id = Some(frame_id.to_owned());
            let engine = self.lock_engine_raw(BackendOperation::Contexts).await?;
            return project_native_frame(
                &engine,
                frame_id,
                targets.active_frames.active_parent_id.clone(),
                true,
            );
        }
        let Some(parked) = targets.active_frames.parked.remove(frame_id) else {
            return Err(BrowserBackendError::SelectionFailed {
                reason: "native frame was not found; call listFrames to refresh topology".into(),
            });
        };
        let NativeParkedFrame {
            engine: parked_engine,
            parent_id,
            owner_node_index,
            sandboxed_modals,
        } = parked;
        let old_engine = {
            let mut active_engine = self
                .engine
                .lock()
                .map_err(|_| poisoned_lock_error(BackendOperation::Contexts, "engine"))?;
            std::mem::replace(&mut *active_engine, parked_engine)
        };
        let active_engine = self.lock_engine_raw(BackendOperation::Contexts).await?;
        let old_frame_id = std::mem::replace(
            &mut targets.active_frames.active_frame_id,
            frame_id.to_owned(),
        );
        let old_parent_id =
            std::mem::replace(&mut targets.active_frames.active_parent_id, parent_id);
        let old_owner_node_index = std::mem::replace(
            &mut targets.active_frames.active_owner_node_index,
            owner_node_index,
        );
        let old_sandboxed_modals = std::mem::replace(
            &mut targets.active_frames.active_sandboxed_modals,
            sandboxed_modals,
        );
        targets.active_frames.focused_frame_id = Some(frame_id.to_owned());
        targets.active_frames.discovered_generation =
            Some(active_engine.document_generation().map_err(native_error)?);
        targets.active_frames.parked.insert(
            old_frame_id,
            NativeParkedFrame {
                engine: old_engine,
                parent_id: old_parent_id,
                owner_node_index: old_owner_node_index,
                sandboxed_modals: old_sandboxed_modals,
            },
        );
        project_native_frame(
            &active_engine,
            frame_id,
            targets.active_frames.active_parent_id.clone(),
            true,
        )
    }

    pub async fn navigate_history(
        &self,
        direction: NativeHistoryDirection,
    ) -> Result<NavigationControlOutcome, BrowserBackendError> {
        let (
            previous_revision,
            owner_id,
            frame_id,
            lifecycle,
            runtime,
            document_replaced,
            initial_generation,
            destroyed_descendant_frame_ids,
            snapshot,
        ) = {
            let mut targets = self.lock_targets(BackendOperation::Navigate)?;
            let mut engine = self.lock_engine_raw(BackendOperation::Navigate).await?;
            let previous_revision = engine.revision();
            let initial_generation = engine.document_generation().map_err(native_error)?;
            let frame_id = targets.active_frames.active_frame_id.clone();
            let destroyed_descendant_frame_ids = targets.active_frames.descendant_ids(&frame_id);
            let cross_document = engine.history_target_is_cross_document(direction) == Some(true);
            let replacement_sandboxed_modals = if cross_document {
                native_frame_sandboxed_modals_for_replacement(
                    &targets.active_frames,
                    &engine,
                    &frame_id,
                )
                .await?
            } else {
                targets.active_frames.active_sandboxed_modals
            };
            let lifecycle = if cross_document {
                let sandboxed_modals = targets.active_frames.active_sandboxed_modals;
                dispatch_native_frame_tree_lifecycle(
                    &mut engine,
                    &mut targets.active_frames,
                    &frame_id,
                    sandboxed_modals,
                    None,
                )
                .await?
            } else {
                NativeFrameLifecycleResult {
                    allowed: true,
                    cancelled: false,
                    navigation: None,
                    effects: Vec::new(),
                }
            };
            let mut runtime = NativeFrameRuntimeEffects {
                browser: NativeQueuedBrowserEffects::default(),
                frame_scripts: Vec::new(),
                events: Vec::new(),
                window_name: engine.config().window_name.clone(),
            };
            let snapshot = if lifecycle.allowed {
                let navigation_revision = engine.revision();
                let snapshot = if let Some(navigation) = lifecycle.navigation.clone() {
                    Some(
                        engine
                            .navigate_request_async_after_lifecycle(navigation, 0, None)
                            .await
                            .map_err(native_error)?,
                    )
                } else {
                    engine
                        .traverse_history_async_after_lifecycle(direction)
                        .await
                        .map_err(native_error)?
                };
                runtime = take_native_frame_runtime_effects(&mut engine, navigation_revision)?;
                snapshot
            } else {
                Some(engine.snapshot().map_err(native_error)?)
            };
            let document_replaced =
                engine.document_generation().map_err(native_error)? != initial_generation;
            if document_replaced {
                targets.active_frames.active_sandboxed_modals = replacement_sandboxed_modals;
            }
            (
                previous_revision,
                engine.config().context_id.clone(),
                frame_id,
                lifecycle,
                runtime,
                document_replaced,
                initial_generation,
                destroyed_descendant_frame_ids,
                snapshot,
            )
        };
        let snapshot = snapshot.ok_or_else(|| BrowserBackendError::UnsupportedOperation {
            operation: match direction {
                NativeHistoryDirection::Back => "back",
                NativeHistoryDirection::Forward => "forward",
            }
            .into(),
            reason: match direction {
                NativeHistoryDirection::Back => "no previous history entry",
                NativeHistoryDirection::Forward => "no forward history entry",
            }
            .into(),
        })?;
        let lifecycle_browser = self
            .process_native_frame_lifecycle_effects(&owner_id, lifecycle.effects)
            .await?;
        self.process_pending_browser_effects((
            lifecycle_browser.0,
            lifecycle_browser.1,
            lifecycle_browser.2,
            lifecycle_browser.3,
            lifecycle_browser.4,
            lifecycle_browser.5,
            lifecycle_browser.6,
        ))
        .await?;
        if document_replaced {
            self.teardown_replaced_document(
                &owner_id,
                &frame_id,
                initial_generation,
                &destroyed_descendant_frame_ids,
            )
            .await?;
            let mut targets = self.lock_targets(BackendOperation::Navigate)?;
            close_native_frame_descendants(&mut targets.active_frames, &frame_id).await?;
            targets.active_frames.discovered_generation = None;
        }
        self.sync_target_name(&owner_id, &runtime.window_name)?;
        self.process_frame_event_effects(&frame_id, runtime.events)
            .await?;
        Box::pin(self.process_pending_frame_scripts(runtime.frame_scripts)).await?;
        let browser = runtime.browser;
        self.process_pending_browser_effects((
            browser.0, browser.1, browser.2, browser.3, browser.4, browser.5, browser.6,
        ))
        .await?;
        self.synchronize_native_service_worker_clients().await?;
        Ok(NavigationControlOutcome {
            action: match direction {
                NativeHistoryDirection::Back => "back",
                NativeHistoryDirection::Forward => "forward",
            }
            .into(),
            previous_revision,
            current_revision: snapshot.revision,
        })
    }

    /// Reload the selected native page without adding a history entry.
    ///
    /// Reload goes through the same target/effect pipeline as an ordinary
    /// navigation so lifecycle scripts, frame state, and browser-owned
    /// effects remain synchronized with the selected target.
    pub async fn reload(&self) -> Result<NavigationControlOutcome, BrowserBackendError> {
        let (target_id, url, previous_revision) =
            {
                let targets = self.lock_targets(BackendOperation::Navigate)?;
                let target_id = targets.active_target_id.clone().ok_or_else(|| {
                    BrowserBackendError::Lifecycle {
                        operation: "reload".into(),
                        state: "no-target-selected".into(),
                        reason: "select an available native page target before reloading".into(),
                    }
                })?;
                let engine = self.lock_engine_raw(BackendOperation::Navigate).await?;
                let url = engine.context().map_err(native_error)?.url;
                (target_id, url, engine.revision())
            };
        let mut navigation = NativeNavigationRequest::get(url);
        navigation.replace_history = true;
        let (
            _,
            popups,
            messages,
            closes,
            navigations,
            service_worker_open_windows,
            service_worker_client_messages,
            page_message_port_commands,
        ) = self
            .navigate_named_target(&target_id, true, &navigation)
            .await?;
        self.process_pending_browser_effects((
            popups,
            messages,
            closes,
            navigations,
            service_worker_open_windows,
            service_worker_client_messages,
            page_message_port_commands,
        ))
        .await?;
        let current_revision = self
            .lock_engine(BackendOperation::Navigate)
            .await?
            .revision();
        Ok(NavigationControlOutcome {
            action: "reload".into(),
            previous_revision,
            current_revision,
        })
    }

    /// Rebuild the active native document owner and reload its current URL.
    /// The operation never changes backend or replays the failed mutation;
    /// it replaces the current history entry and returns the new revision.
    pub async fn recover(&self) -> Result<NavigationControlOutcome, BrowserBackendError> {
        let proxy_updates = self.active_window_proxy_updates().await?;
        let (target_id, opener_id, previous_revision) =
            {
                let targets = self.lock_targets(BackendOperation::Navigate)?;
                let target_id = targets.active_target_id.clone().ok_or_else(|| {
                    BrowserBackendError::Lifecycle {
                        operation: "recover".into(),
                        state: "no-target-selected".into(),
                        reason: "select an available native page target before recovery".into(),
                    }
                })?;
                let engine = self.lock_engine_raw(BackendOperation::Navigate).await?;
                (
                    target_id,
                    targets.active_opener_id.clone(),
                    engine.revision(),
                )
            };
        let (
            popups,
            messages,
            closes,
            navigations,
            service_worker_open_windows,
            service_worker_client_messages,
            page_message_port_commands,
            window_name,
            current_revision,
            outgoing_document_generation,
            frame_id,
            destroyed_descendant_frame_ids,
        ) = {
            let targets = self.lock_targets(BackendOperation::Navigate)?;
            let frame_id = targets.active_frames.active_frame_id.clone();
            let destroyed_descendant_frame_ids = targets.active_frames.descendant_ids(&frame_id);
            let mut engine = self.lock_engine_raw(BackendOperation::Navigate).await?;
            let outgoing_document_generation =
                engine.document_generation().map_err(native_error)?;
            engine
                .sync_window_proxies(&proxy_updates)
                .await
                .map_err(native_error)?;
            let snapshot = engine.recover_async().await.map_err(native_error)?;
            let popups = engine.take_pending_popups();
            let messages = engine.take_pending_post_messages();
            let closes = engine.take_pending_window_closes();
            let navigations = engine.take_pending_window_navigations();
            let service_worker_open_windows = engine.take_pending_service_worker_open_windows();
            let service_worker_client_messages =
                engine.take_pending_service_worker_client_messages();
            let page_message_port_commands =
                take_native_worker_coordinator_effects(&mut engine).map_err(native_error)?;
            let window_name = engine.config().window_name.clone();
            project_native_target(&engine, &target_id, opener_id, true)?;
            (
                popups,
                messages,
                closes,
                navigations,
                service_worker_open_windows,
                service_worker_client_messages,
                page_message_port_commands,
                window_name,
                snapshot.revision,
                outgoing_document_generation,
                frame_id,
                destroyed_descendant_frame_ids,
            )
        };
        self.teardown_replaced_document(
            &target_id,
            &frame_id,
            outgoing_document_generation,
            &destroyed_descendant_frame_ids,
        )
        .await?;
        let mut targets = self.lock_targets(BackendOperation::Contexts)?;
        close_native_frame_descendants(&mut targets.active_frames, &frame_id).await?;
        targets.active_frames = NativeFrameState::new(&target_id);
        targets.active_name = native_window_name(&window_name);
        drop(targets);
        self.process_pending_browser_effects((
            popups,
            messages,
            closes,
            navigations,
            service_worker_open_windows,
            service_worker_client_messages,
            page_message_port_commands,
        ))
        .await?;
        Ok(NavigationControlOutcome {
            action: "recover".into(),
            previous_revision,
            current_revision,
        })
    }

    /// Return the logical viewport used by native point routing and capture.
    pub fn viewport_size(&self) -> Result<(f64, f64), BrowserBackendError> {
        let engine = self.try_lock_engine(BackendOperation::Capture)?;
        Ok((
            f64::from(engine.config().viewport.width),
            f64::from(engine.config().viewport.height),
        ))
    }

    pub fn profile_for(glass_version: &str) -> Result<BackendProfile, BrowserBackendError> {
        if glass_version.is_empty() {
            return Err(BrowserBackendError::InvalidConfiguration {
                field: "glass version".into(),
                reason: "glass version must not be empty".into(),
            });
        }
        let supported = [
            BrowserCapability::Lifecycle,
            BrowserCapability::Navigation,
            BrowserCapability::Contexts,
            BrowserCapability::Evidence,
            BrowserCapability::Action,
            BrowserCapability::Effects,
            BrowserCapability::Script,
            BrowserCapability::Capture,
            BrowserCapability::Storage,
            BrowserCapability::Prompts,
            BrowserCapability::Downloads,
        ];
        let mut capabilities = BTreeMap::new();
        for capability in supported {
            let limitations = match capability {
                BrowserCapability::Navigation => {
                    vec![
                        "bounded local/HTTP(S) document/form navigation, validation, parser/lifecycle script ordering, and selected parent-brokered stylesheet/CSS import/font, image/media, and classic/module resources".into(),
                        "bounded parent-brokered HTML image preloads with document-local URL-matched reuse".into(),
                        "complete preload destination/CORS/integrity matching and fetch-priority scheduling remain open".into(),
                        "full browser-wide page-loading parity, all resource initiators, and standards-complete parser timing remain open".into(),
                    ]
                }
                BrowserCapability::Evidence => {
                    vec!["bounded URL, title, and visible text only; no DOM or pixels".into()]
                }
                BrowserCapability::Action => {
                    vec![
                        "bounded click/type/key/shortcut/clear/check/select/scroll, form defaults, root and nested scrolling with history restoration, and point targets; advanced selection geometry and IME remain open".into(),
                    ]
                }
                BrowserCapability::Effects => {
                    vec![
                        "bounded changed/revision signal; native event details remain internal"
                            .into(),
                    ]
                }
                BrowserCapability::Script => vec![
                    "bounded QuickJS DOM/events, module graphs/task turns, Dedicated/Shared/ServiceWorker API slices, and bounded WebSocket/EventSource transports".into(),
                    "parent-owned Fetch/CORS and XHR cover text/binary bodies, FormData/File/Blob/URLSearchParams, and bounded streams; selected script/style/image/media resource loads are bounded".into(),
                    "Full Web IDL identity, task-source/scheduler parity, and browser-wide API/resource conformance remain open".into(),
                ],
                BrowserCapability::Capture => {
                    vec![
                        "bounded PNG, JPEG, WebP, or PDF of the current logical page surface; screenshot-containing evidence remains a separate evidence schema".into(),
                    ]
                }
                BrowserCapability::Contexts => vec![
                    "up to 32 independent native page targets with one explicitly selected active context".into(),
                ],
                BrowserCapability::Storage => vec![
                    "bounded origin-keyed Web Storage/cookies, IndexedDB stores/transactions/indexes/cursors, and profile persistence; full browser storage parity remains open".into(),
                ],
                BrowserCapability::Prompts => vec![
                    "bounded alert, confirm, and prompt metadata is surfaced and can be accepted or dismissed; modal JavaScript continuation remains a separate browser-loop gate".into(),
                ],
                BrowserCapability::Downloads => vec![
                    "bounded HTTP(S) anchor download attributes, parent-owned queued transfer, safe collision-free file writes, and completion IDs; programmatic download APIs, chooser UI, and streaming transfer parity remain open".into(),
                ],
                BrowserCapability::Lifecycle => {
                    vec!["close is terminal for the engine instance".into()]
                }
            };
            capabilities.insert(
                capability,
                CapabilityDescriptor {
                    level: SupportLevel::Available,
                    portability: Portability::SemanticPortable,
                    dependencies: Vec::new(),
                    limitations,
                },
            );
        }
        let profile = BackendProfile {
            schema_version: BROWSER_BACKEND_SCHEMA_VERSION,
            identity: crate::browser_backend::BackendIdentity {
                backend_id: NATIVE_ENGINE_BACKEND_ID.into(),
                version: NATIVE_ENGINE_BACKEND_VERSION.into(),
                browser: crate::browser_backend::BrowserVersionRange {
                    family: NATIVE_ENGINE_BROWSER_FAMILY.into(),
                    minimum: None,
                    maximum: None,
                },
                certification: CertificationProfile {
                    level: CertificationLevel::Partial,
                    glass_version: glass_version.into(),
                    tested_capabilities: supported.to_vec(),
                    limitations: vec![
                        "network navigation and scripting are bounded web-platform slices, not browser parity".into(),
                        "in-process local execution is not a security boundary for hostile content; external documents use the sandboxed content worker".into(),
                        "bounded Web Storage, cookies, IndexedDB databases/stores/transactions/indexes/cursors/structured values, and profile persistence; full browser storage parity remains open".into(),
                        "actions are limited to bounded click/type/key/shortcut/clear/check/select/scroll, form defaults, root/nested scrolling with history restoration, and point targets".into(),
                        "JavaScript alert, confirm, and prompt calls are surfaced through the native prompt lifecycle".into(),
                        "download links use a bounded parent-owned transfer queue and authorized destination; popup, chooser, and general download API parity remain open".into(),
                    ],
                },
            },
            capabilities,
        };
        profile.validate()?;
        Ok(profile)
    }

    fn lock_targets(
        &self,
        operation: BackendOperation,
    ) -> Result<MutexGuard<'_, NativeTargetState>, BrowserBackendError> {
        if operation != BackendOperation::Close {
            self.check_async_effect_pump_error()?;
        }
        self.targets
            .lock()
            .map_err(|_| poisoned_lock_error(operation, "target registry"))
    }

    async fn lock_engine_raw(
        &self,
        operation: BackendOperation,
    ) -> Result<tokio::sync::OwnedMutexGuard<NativeEngine>, BrowserBackendError> {
        if operation != BackendOperation::Close {
            self.check_async_effect_pump_error()?;
        }
        let owner = self
            .engine
            .lock()
            .map_err(|_| poisoned_lock_error(operation, "engine"))?
            .clone();
        Ok(owner.lock_owned().await)
    }

    fn try_lock_engine_raw(
        &self,
        operation: BackendOperation,
    ) -> Result<tokio::sync::OwnedMutexGuard<NativeEngine>, BrowserBackendError> {
        if operation != BackendOperation::Close {
            self.check_async_effect_pump_error()?;
        }
        let owner = self
            .engine
            .lock()
            .map_err(|_| poisoned_lock_error(operation, "engine"))?
            .clone();
        try_lock_native_engine_owner(&owner, operation, "active native engine")
    }

    async fn lock_engine(
        &self,
        operation: BackendOperation,
    ) -> Result<tokio::sync::OwnedMutexGuard<NativeEngine>, BrowserBackendError> {
        let has_active_target = self.lock_targets(operation)?.active_target_id.is_some();
        if !has_active_target {
            return Err(BrowserBackendError::Lifecycle {
                operation: operation_name(operation).into(),
                state: "no-target-selected".into(),
                reason: "select an available native page target before this operation".into(),
            });
        }
        self.lock_engine_raw(operation).await
    }

    fn try_lock_engine(
        &self,
        operation: BackendOperation,
    ) -> Result<tokio::sync::OwnedMutexGuard<NativeEngine>, BrowserBackendError> {
        let has_active_target = self.lock_targets(operation)?.active_target_id.is_some();
        if !has_active_target {
            return Err(BrowserBackendError::Lifecycle {
                operation: operation_name(operation).into(),
                state: "no-target-selected".into(),
                reason: "select an available native page target before this operation".into(),
            });
        }
        self.try_lock_engine_raw(operation)
    }
}

impl NativeEngineBackend {
    async fn synchronize_native_service_worker_clients(&self) -> Result<(), BrowserBackendError> {
        self.synchronize_native_service_worker_clients_with_conflicts(0)
            .await
    }

    async fn synchronize_native_service_worker_clients_with_conflicts(
        &self,
        mut topology_conflicts: usize,
    ) -> Result<(), BrowserBackendError> {
        let _sync_guard = self.service_worker_client_sync.lock().await;
        let (sync_owners, retired_frames, committed_snapshot) = loop {
            let mut targets_snapshot = {
                let targets = self.lock_targets(BackendOperation::Contexts)?;
                let Some(active_target_id) = targets.active_target_id.clone() else {
                    return Ok(());
                };
                let active_engine = self
                    .engine
                    .lock()
                    .map_err(|_| poisoned_lock_error(BackendOperation::Contexts, "engine"))?
                    .clone();
                let mut snapshots = Vec::with_capacity(targets.parked.len() + 1);
                snapshots.push(NativeServiceWorkerTargetSnapshot {
                    target_id: active_target_id,
                    engine: active_engine,
                    original_frames: targets.active_frames.clone(),
                    reconciled_frames: targets.active_frames.clone(),
                    active: true,
                });
                snapshots.extend(targets.parked.iter().map(|(target_id, target)| {
                    NativeServiceWorkerTargetSnapshot {
                        target_id: target_id.clone(),
                        engine: Arc::clone(&target.engine),
                        original_frames: target.frames.clone(),
                        reconciled_frames: target.frames.clone(),
                        active: false,
                    }
                }));
                snapshots
            };

            for snapshot in &mut targets_snapshot {
                let mut engine = lock_native_engine_owner(&snapshot.engine).await;
                if snapshot.active
                    && engine.lifecycle() != super::native_engine::NativeLifecycleState::Running
                {
                    return Ok(());
                }
                if engine.lifecycle() == super::native_engine::NativeLifecycleState::Running {
                    reconcile_native_frame_tree(&mut snapshot.reconciled_frames, &mut engine)
                        .await?;
                }
            }

            let mut targets = self.lock_targets(BackendOperation::Contexts)?;
            let current_active_engine = self
                .engine
                .lock()
                .map_err(|_| poisoned_lock_error(BackendOperation::Contexts, "engine"))?
                .clone();
            let topology_matches = native_service_worker_topology_matches_snapshot(
                &targets,
                &current_active_engine,
                &targets_snapshot,
                false,
            );
            if !topology_matches {
                drop(targets);
                topology_conflicts = topology_conflicts.saturating_add(1);
                if topology_conflicts >= MAX_NATIVE_SERVICE_WORKER_TOPOLOGY_CONFLICTS {
                    return Err(BrowserBackendError::SelectionFailed {
                        reason: "native target/frame topology changed repeatedly during ServiceWorker synchronization".into(),
                    });
                }
                continue;
            }

            targets.active_frames = targets_snapshot[0].reconciled_frames.clone();
            for snapshot in targets_snapshot.iter().skip(1) {
                targets
                    .parked
                    .get_mut(&snapshot.target_id)
                    .expect("parked target remains present after topology validation")
                    .frames = snapshot.reconciled_frames.clone();
            }

            let mut retired_frames = std::mem::take(&mut targets.active_frames.pending_retired)
                .into_iter()
                .map(|frame| (targets_snapshot[0].target_id.clone(), frame))
                .collect::<Vec<_>>();
            for (target_id, target) in &mut targets.parked {
                retired_frames.extend(
                    std::mem::take(&mut target.frames.pending_retired)
                        .into_iter()
                        .map(|frame| (target_id.clone(), frame)),
                );
            }
            for snapshot in &mut targets_snapshot {
                snapshot.reconciled_frames.pending_retired.clear();
            }

            let active_frame_id = targets.active_frames.active_frame_id.clone();
            let focused_frame_id = targets
                .active_frames
                .focused_frame_id
                .clone()
                .unwrap_or_else(|| active_frame_id.clone());
            let active_frame_type = if targets.active_frames.active_parent_id.is_some() {
                "nested"
            } else {
                "top-level"
            };
            let mut sync_owners = vec![NativeServiceWorkerSyncOwner {
                engine: Arc::clone(&targets_snapshot[0].engine),
                frame_type: active_frame_type,
                focused: focused_frame_id == active_frame_id,
                active: true,
            }];
            sync_owners.extend(
                targets
                    .active_frames
                    .parked
                    .iter()
                    .map(|(frame_id, frame)| NativeServiceWorkerSyncOwner {
                        engine: Arc::clone(&frame.engine),
                        frame_type: if frame.parent_id.is_some() {
                            "nested"
                        } else {
                            "top-level"
                        },
                        focused: focused_frame_id == *frame_id,
                        active: false,
                    }),
            );
            for target in targets.parked.values() {
                sync_owners.push(NativeServiceWorkerSyncOwner {
                    engine: Arc::clone(&target.engine),
                    frame_type: if target.frames.active_parent_id.is_some() {
                        "nested"
                    } else {
                        "top-level"
                    },
                    focused: false,
                    active: false,
                });
                sync_owners.extend(target.frames.parked.values().map(|frame| {
                    NativeServiceWorkerSyncOwner {
                        engine: Arc::clone(&frame.engine),
                        frame_type: if frame.parent_id.is_some() {
                            "nested"
                        } else {
                            "top-level"
                        },
                        focused: false,
                        active: false,
                    }
                }));
            }
            drop(targets);
            break (sync_owners, retired_frames, targets_snapshot);
        };

        let service_worker_sync_result: Result<bool, BrowserBackendError> = async {
            let mut local_leases = Vec::new();
            let mut active_storage_path = None;
            for owner in &sync_owners {
                let mut engine = lock_native_engine_owner(&owner.engine).await;
                if engine.lifecycle() != super::native_engine::NativeLifecycleState::Running {
                    if owner.active {
                        break;
                    }
                    continue;
                }
                if !engine.content_process_healthy() {
                    // An aborted navigation can retire the content worker
                    // while leaving its last committed document snapshot
                    // intact. Inspection remains available from that snapshot;
                    // the next mutating operation will start a fresh worker.
                    if owner.active {
                        break;
                    }
                    continue;
                }
                engine
                    .synchronize_service_worker_registrations()
                    .await
                    .map_err(native_error)?;
                if owner.active {
                    active_storage_path = Some(engine.config().storage_path.clone());
                }
                local_leases
                    .push(engine.service_worker_client_lease(owner.frame_type, owner.focused));
            }

            let Some(storage_path) = active_storage_path else {
                return Ok(true);
            };
            let clients = {
                let targets = self.lock_targets(BackendOperation::Contexts)?;
                let current_active_engine = self
                    .engine
                    .lock()
                    .map_err(|_| poisoned_lock_error(BackendOperation::Contexts, "engine"))?
                    .clone();
                let topology_matches = native_service_worker_topology_matches_snapshot(
                    &targets,
                    &current_active_engine,
                    &committed_snapshot,
                    true,
                );
                if !topology_matches {
                    return Ok(false);
                }
                let clients = synchronize_service_worker_client_leases(
                    storage_path.as_deref(),
                    &local_leases,
                )
                .map_err(native_error)?;
                drop(targets);
                clients
            };
            #[cfg(test)]
            let mut first_owner_for_test_hook = true;
            for owner in &sync_owners {
                let mut engine = lock_native_engine_owner(&owner.engine).await;
                if engine.lifecycle() == super::native_engine::NativeLifecycleState::Running {
                    engine
                        .replace_service_worker_clients(clients.clone())
                        .await
                        .map_err(native_error)?;
                }
                #[cfg(test)]
                if first_owner_for_test_hook {
                    first_owner_for_test_hook = false;
                    let hook = self
                        .service_worker_client_publication_hook
                        .lock()
                        .map_err(|_| {
                            poisoned_lock_error(
                                BackendOperation::Contexts,
                                "ServiceWorker publication test hook",
                            )
                        })?
                        .take();
                    if let Some(hook) = hook {
                        hook.reached.notify_one();
                        hook.resume.notified().await;
                    }
                }
            }
            let targets = self.lock_targets(BackendOperation::Contexts)?;
            let current_active_engine = self
                .engine
                .lock()
                .map_err(|_| poisoned_lock_error(BackendOperation::Contexts, "engine"))?
                .clone();
            let topology_matches = native_service_worker_topology_matches_snapshot(
                &targets,
                &current_active_engine,
                &committed_snapshot,
                true,
            );
            Ok(topology_matches)
        }
        .await;

        drop(_sync_guard);
        let mut first_error = None;
        for (context_id, retired) in retired_frames {
            if let Err(error) = self
                .close_shared_worker_owners_for_frame(&context_id, &retired.frame_id)
                .await
            {
                first_error.get_or_insert(error);
            }
            if let Err(error) = self.clear_page_message_port_routes_for_frame(&retired.frame_id) {
                first_error.get_or_insert(error);
            }
            let mut retired_engine = lock_native_engine_owner(&retired.engine).await;
            if retired_engine.lifecycle() == super::native_engine::NativeLifecycleState::Running
                && let Err(error) = retired_engine.close_async().await.map_err(native_error)
            {
                first_error.get_or_insert(error);
            }
        }
        match service_worker_sync_result {
            Ok(true) => first_error.map_or(Ok(()), Err),
            Ok(false) => {
                if let Some(error) = first_error {
                    return Err(error);
                }
                topology_conflicts = topology_conflicts.saturating_add(1);
                if topology_conflicts >= MAX_NATIVE_SERVICE_WORKER_TOPOLOGY_CONFLICTS {
                    return Err(BrowserBackendError::SelectionFailed {
                        reason: "native target/frame topology changed repeatedly during ServiceWorker client publication".into(),
                    });
                }
                Box::pin(
                    self.synchronize_native_service_worker_clients_with_conflicts(
                        topology_conflicts,
                    ),
                )
                .await
            }
            Err(error) => Err(error),
        }
    }

    async fn initialize_backend(&self) -> Result<BackendResponse, BrowserBackendError> {
        let mut engine = self.lock_engine(BackendOperation::Initialize).await?;
        engine.initialize_async().await.map_err(native_error)?;
        let active_context_id = engine.config().context_id.clone();
        let popup_requests = engine.take_pending_popups();
        let post_messages = engine.take_pending_post_messages();
        let window_closes = engine.take_pending_window_closes();
        let window_navigations = engine.take_pending_window_navigations();
        let service_worker_open_windows = engine.take_pending_service_worker_open_windows();
        let service_worker_client_messages = engine.take_pending_service_worker_client_messages();
        let page_message_port_commands =
            take_native_worker_coordinator_effects(&mut engine).map_err(native_error)?;
        let window_name = engine.config().window_name.clone();
        drop(engine);
        self.sync_target_name(&active_context_id, &window_name)?;
        self.process_pending_browser_effects((
            popup_requests,
            post_messages,
            window_closes,
            window_navigations,
            service_worker_open_windows,
            service_worker_client_messages,
            page_message_port_commands,
        ))
        .await?;
        self.synchronize_native_service_worker_clients().await?;
        Ok(BackendResponse::Unit)
    }
}

impl BrowserBackend for NativeEngineBackend {
    fn profile(&self) -> &BackendProfile {
        &self.profile
    }

    fn dispatch<'a>(
        &'a self,
        operation: BackendOperation,
        request: BackendRequest,
    ) -> BackendFuture<'a, BackendResponse> {
        if matches!(
            (&operation, &request),
            (BackendOperation::Initialize, BackendRequest::Initialize)
        ) {
            return Box::pin(async move {
                request.validate()?;
                self.profile
                    .require_operation(operation, SupportLevel::Available)?;
                let _operation_guard = Arc::clone(&self.backend_operation_gate).lock_owned().await;
                self.check_async_effect_pump_error()?;
                self.initialize_backend().await
            });
        }

        Box::pin(async move {
            request.validate()?;
            self.profile
                .require_operation(operation, SupportLevel::Available)?;
            if matches!(
                (&operation, &request),
                (BackendOperation::Close, BackendRequest::Close)
            ) {
                let pump_result = self.stop_async_effect_pump().await;
                let close_result = self.close_all().await;
                close_result?;
                pump_result?;
                return Ok(BackendResponse::Unit);
            }
            let _operation_guard = Arc::clone(&self.backend_operation_gate).lock_owned().await;
            self.check_async_effect_pump_error()?;
            if !matches!(operation, BackendOperation::Initialize) {
                self.synchronize_native_service_worker_clients().await?;
            }
            let proxy_updates = if matches!(
                operation,
                BackendOperation::Navigate
                    | BackendOperation::Action
                    | BackendOperation::Effects
                    | BackendOperation::Script
                    | BackendOperation::Prompt
            ) {
                Some(self.active_window_proxy_updates().await?)
            } else {
                None
            };
            let frame_script_bindings = if matches!(operation, BackendOperation::Script) {
                Some(self.frame_script_bindings().await?)
            } else {
                None
            };
            let frame_script_context = if matches!(operation, BackendOperation::Script) {
                Some(self.frame_script_context().await?)
            } else {
                None
            };
            let selected_frame_id = if matches!(
                operation,
                BackendOperation::Navigate | BackendOperation::Action | BackendOperation::Script
            ) {
                Some(self.active_frame_id()?)
            } else {
                None
            };
            if let (BackendOperation::Action, BackendRequest::Action(action_request)) =
                (&operation, &request)
            {
                let point_click = match &action_request.action {
                    SemanticAction::Click { target } => Some((target.as_str(), 0)),
                    SemanticAction::ClickWithModifiers { target, modifiers } => {
                        Some((target.as_str(), modifiers.native_mask()))
                    }
                    _ => None,
                };
                if let Some((target, modifiers)) = point_click
                    && let Some(response) = self
                        .dispatch_point_click(&action_request.context_id, target, modifiers)
                        .await?
                {
                    self.synchronize_native_service_worker_clients().await?;
                    return Ok(response);
                }
            }
            if let (BackendOperation::Action, BackendRequest::Action(action_request)) =
                (&operation, &request)
                && let Some(response) = self
                    .dispatch_locator_action(&action_request.context_id, &action_request.action)
                    .await?
            {
                self.synchronize_native_service_worker_clients().await?;
                return Ok(response);
            }
            if let (BackendOperation::Action, BackendRequest::Action(action_request)) =
                (&operation, &request)
            {
                let focused_action = match &action_request.action {
                    SemanticAction::KeyDown { key } => {
                        Some(NativeAction::KeyDown { key: key.clone() })
                    }
                    SemanticAction::KeyUp { key } => Some(NativeAction::KeyUp { key: key.clone() }),
                    SemanticAction::Shortcut { shortcut } => Some(NativeAction::Shortcut {
                        shortcut: shortcut.clone(),
                    }),
                    SemanticAction::KeyPress { key } => {
                        Some(NativeAction::KeyPress { key: key.clone() })
                    }
                    _ => None,
                };
                if let Some(focused_action) = focused_action
                    && let Some(response) = self
                        .dispatch_focused_frame_action(&action_request.context_id, focused_action)
                        .await?
                {
                    self.synchronize_native_service_worker_clients().await?;
                    return Ok(response);
                }
            }
            if let (BackendOperation::Navigate, BackendRequest::Navigate(navigation)) =
                (&operation, &request)
            {
                return self
                    .navigate_active_frame_request(
                        &navigation.url,
                        proxy_updates.as_deref().unwrap_or_default(),
                    )
                    .await;
            }
            let mut engine = self.lock_engine(operation).await?;
            if let Some(proxy_updates) = proxy_updates.as_deref() {
                engine
                    .sync_window_proxies(proxy_updates)
                    .await
                    .map_err(native_error)?;
            }
            if let Some(bindings) = frame_script_bindings {
                engine.set_frame_script_bindings(bindings);
            }
            if let Some(context) = frame_script_context {
                engine.set_frame_script_context(context);
            }
            let active_context_id = engine.config().context_id.clone();
            match (operation, request) {
                (BackendOperation::Initialize, BackendRequest::Initialize) => {
                    engine.initialize_async().await.map_err(native_error)?;
                    let popup_requests = engine.take_pending_popups();
                    let post_messages = engine.take_pending_post_messages();
                    let window_closes = engine.take_pending_window_closes();
                    let window_navigations = engine.take_pending_window_navigations();
                    let service_worker_open_windows =
                        engine.take_pending_service_worker_open_windows();
                    let service_worker_client_messages =
                        engine.take_pending_service_worker_client_messages();
                    let page_message_port_commands =
                        take_native_worker_coordinator_effects(&mut engine)
                            .map_err(native_error)?;
                    let window_name = engine.config().window_name.clone();
                    drop(engine);
                    self.sync_target_name(&active_context_id, &window_name)?;
                    self.process_pending_browser_effects((
                        popup_requests,
                        post_messages,
                        window_closes,
                        window_navigations,
                        service_worker_open_windows,
                        service_worker_client_messages,
                        page_message_port_commands,
                    ))
                    .await?;
                    self.synchronize_native_service_worker_clients().await?;
                    Ok(BackendResponse::Unit)
                }
                (BackendOperation::Navigate, BackendRequest::Navigate(request)) => {
                    let _ = request;
                    Err(BrowserBackendError::Lifecycle {
                        operation: "navigate".into(),
                        state: "dispatch-bypass".into(),
                        reason: "native navigation must pass the frame-tree lifecycle gate".into(),
                    })
                }
                (BackendOperation::Contexts, BackendRequest::Contexts(_request)) => {
                    let context = engine.context().map_err(native_error)?;
                    Ok(BackendResponse::Contexts(vec![BrowsingContext {
                        context_id: context.context_id,
                        url: context.url,
                        active: context.active,
                    }]))
                }
                (BackendOperation::Evidence, BackendRequest::Evidence(request)) => {
                    require_context_id(&request.context_id, &active_context_id)?;
                    if matches!(
                        request.level,
                        EvidenceLevel::Screenshot | EvidenceLevel::Combined
                    ) {
                        return Err(BrowserBackendError::UnsupportedOperation {
                            operation: "evidence".into(),
                            reason: "native evidence does not carry image data; use the capture operation".into(),
                        });
                    }
                    let snapshot = engine.snapshot().map_err(native_error)?;
                    Ok(BackendResponse::Evidence(EvidenceResult {
                        context_id: active_context_id.clone(),
                        revision: snapshot.revision,
                        url: snapshot.url,
                        title: snapshot.title,
                        visible_text: snapshot.visible_text,
                        complete: matches!(request.level, EvidenceLevel::Compact)
                            && !snapshot.title_truncated
                            && !snapshot.text_truncated,
                    }))
                }
                (BackendOperation::Action, BackendRequest::Action(request)) => {
                    require_context_id(&request.context_id, &active_context_id)?;
                    let updates_focus = matches!(
                        &request.action,
                        SemanticAction::Click { .. }
                            | SemanticAction::ClickWithModifiers { .. }
                            | SemanticAction::DoubleClick { .. }
                            | SemanticAction::Drag { .. }
                            | SemanticAction::Type { .. }
                            | SemanticAction::Clear { .. }
                            | SemanticAction::Check { .. }
                            | SemanticAction::Uncheck { .. }
                            | SemanticAction::Select { .. }
                            | SemanticAction::KeyDown { .. }
                            | SemanticAction::KeyUp { .. }
                            | SemanticAction::Shortcut { .. }
                            | SemanticAction::KeyPress { .. }
                    );
                    let action = match request.action {
                        SemanticAction::Click { target } => NativeAction::Click { target },
                        SemanticAction::ClickWithModifiers { target, modifiers } => {
                            NativeAction::ClickWithModifiers {
                                target,
                                modifiers: modifiers.native_mask(),
                            }
                        }
                        SemanticAction::DoubleClick { target } => {
                            NativeAction::DoubleClick { target }
                        }
                        SemanticAction::Hover { target } => NativeAction::Hover { target },
                        SemanticAction::Drag {
                            source,
                            destination,
                        } => NativeAction::Drag {
                            source,
                            destination,
                        },
                        SemanticAction::Type { target, text } => {
                            NativeAction::Type { target, text }
                        }
                        SemanticAction::Clear { target } => NativeAction::Clear { target },
                        SemanticAction::Check { target } => NativeAction::Check { target },
                        SemanticAction::Uncheck { target } => NativeAction::Uncheck { target },
                        SemanticAction::Select { target, value } => {
                            NativeAction::Select { target, value }
                        }
                        SemanticAction::KeyDown { key } => NativeAction::KeyDown { key },
                        SemanticAction::KeyUp { key } => NativeAction::KeyUp { key },
                        SemanticAction::Shortcut { shortcut } => {
                            NativeAction::Shortcut { shortcut }
                        }
                        SemanticAction::KeyPress { key } => NativeAction::KeyPress { key },
                        SemanticAction::Scroll { delta_x, delta_y } => {
                            NativeAction::Scroll { delta_x, delta_y }
                        }
                        SemanticAction::ScrollTarget {
                            target,
                            delta_x,
                            delta_y,
                        } => NativeAction::ScrollTarget {
                            target,
                            delta_x,
                            delta_y,
                        },
                    };
                    let previous_revision = engine.revision();
                    let outcome = engine.action_async(action).await.map_err(native_error)?;
                    let event_effects = engine
                        .effects_since(previous_revision)
                        .map_err(native_error)?
                        .effects;
                    let popup_requests = engine.take_pending_popups();
                    let post_messages = engine.take_pending_post_messages();
                    let window_closes = engine.take_pending_window_closes();
                    let window_navigations = engine.take_pending_window_navigations();
                    let service_worker_open_windows =
                        engine.take_pending_service_worker_open_windows();
                    let service_worker_client_messages =
                        engine.take_pending_service_worker_client_messages();
                    let page_message_port_commands =
                        take_native_worker_coordinator_effects(&mut engine)
                            .map_err(native_error)?;
                    let window_name = engine.config().window_name.clone();
                    drop(engine);
                    self.sync_target_name(&active_context_id, &window_name)?;
                    if updates_focus && let Some(frame_id) = selected_frame_id.as_deref() {
                        self.set_active_frame_focus(frame_id)?;
                    }
                    if let Some(frame_id) = selected_frame_id.as_deref() {
                        self.process_selected_frame_events(frame_id, event_effects)
                            .await?;
                    }
                    self.process_pending_browser_effects((
                        popup_requests,
                        post_messages,
                        window_closes,
                        window_navigations,
                        service_worker_open_windows,
                        service_worker_client_messages,
                        page_message_port_commands,
                    ))
                    .await?;
                    self.synchronize_native_service_worker_clients().await?;
                    Ok(BackendResponse::Action(ActionResult {
                        context_id: active_context_id.clone(),
                        revision: outcome.revision,
                        accepted: outcome.accepted,
                    }))
                }
                (BackendOperation::Effects, BackendRequest::Effects(request)) => {
                    require_context_id(&request.context_id, &active_context_id)?;
                    let snapshot = engine
                        .effects_since(request.since_revision)
                        .map_err(native_error)?;
                    Ok(BackendResponse::Effects(EffectsResult {
                        context_id: active_context_id.clone(),
                        revision: snapshot.revision,
                        changed: snapshot.changed,
                    }))
                }
                (BackendOperation::Script, BackendRequest::Script(request)) => {
                    require_context_id(&request.context_id, &active_context_id)?;
                    let previous_revision = engine.revision();
                    let value = engine
                        .evaluate_async(request.source)
                        .await
                        .map_err(native_error)?;
                    let event_effects = engine
                        .effects_since(previous_revision)
                        .map_err(native_error)?
                        .effects;
                    let frame_scripts = engine.take_pending_frame_scripts();
                    let popup_requests = engine.take_pending_popups();
                    let post_messages = engine.take_pending_post_messages();
                    let window_closes = engine.take_pending_window_closes();
                    let window_navigations = engine.take_pending_window_navigations();
                    let service_worker_open_windows =
                        engine.take_pending_service_worker_open_windows();
                    let service_worker_client_messages =
                        engine.take_pending_service_worker_client_messages();
                    let page_message_port_commands =
                        take_native_worker_coordinator_effects(&mut engine)
                            .map_err(native_error)?;
                    let window_name = engine.config().window_name.clone();
                    drop(engine);
                    self.sync_target_name(&active_context_id, &window_name)?;
                    if let Some(frame_id) = selected_frame_id.as_deref() {
                        self.process_selected_frame_events(frame_id, event_effects)
                            .await?;
                    }
                    self.process_pending_frame_scripts(frame_scripts).await?;
                    self.process_pending_browser_effects((
                        popup_requests,
                        post_messages,
                        window_closes,
                        window_navigations,
                        service_worker_open_windows,
                        service_worker_client_messages,
                        page_message_port_commands,
                    ))
                    .await?;
                    self.synchronize_native_service_worker_clients().await?;
                    Ok(BackendResponse::Script(ScriptResult { value }))
                }
                (BackendOperation::Capture, BackendRequest::Capture(request)) => {
                    require_context_id(&request.context_id, &active_context_id)?;
                    let format = request.format;
                    let bytes = match format {
                        CaptureFormat::Png | CaptureFormat::Jpeg => {
                            drop(engine);
                            let visual_format = match format {
                                CaptureFormat::Png => VisualFormat::Png,
                                CaptureFormat::Jpeg => VisualFormat::Jpeg,
                                CaptureFormat::Pdf => unreachable!("PDF handled separately"),
                            };
                            let quality = (format == CaptureFormat::Jpeg).then_some(80);
                            let capture = self
                                .capture_visual(&VisualCaptureOptions {
                                    format: visual_format,
                                    quality,
                                    ..VisualCaptureOptions::default()
                                })
                                .await?;
                            base64::engine::general_purpose::STANDARD
                                .decode(capture.data.as_bytes())
                                .map_err(|error| BrowserBackendError::InvalidConfiguration {
                                    field: "native capture payload".into(),
                                    reason: error.to_string(),
                                })?
                        }
                        CaptureFormat::Pdf => {
                            let snapshot = engine.snapshot().map_err(native_error)?;
                            drop(engine);
                            super::native_pdf::render_snapshot(
                                &snapshot,
                                &super::session::PdfOptions::default(),
                            )
                            .map_err(|error| {
                                BrowserBackendError::InvalidConfiguration {
                                    field: "native PDF".into(),
                                    reason: error.to_string(),
                                }
                            })?
                        }
                    };
                    Ok(BackendResponse::Capture(CaptureResult { format, bytes }))
                }
                (BackendOperation::Storage, BackendRequest::Storage(request)) => {
                    require_context_id(&request.context_id, &active_context_id)?;
                    let entries = engine
                        .storage_async(request.scope, request.operation)
                        .await
                        .map_err(native_error)?;
                    Ok(BackendResponse::Storage(StorageResult { entries }))
                }
                (BackendOperation::Prompt, BackendRequest::Prompt(request)) => {
                    require_context_id(&request.context_id, &active_context_id)?;
                    Ok(BackendResponse::Prompt(
                        engine
                            .resolve_dialog(request.decision)
                            .map_err(native_error)?,
                    ))
                }
                (BackendOperation::Download, BackendRequest::Download(request)) => {
                    require_context_id(&request.context_id, &active_context_id)?;
                    match request.operation {
                        DownloadOperation::List => Ok(BackendResponse::Download(DownloadResult {
                            download_ids: engine.download_ids().map_err(native_error)?,
                        })),
                        DownloadOperation::Cancel { download_id } => {
                            engine.cancel_download(&download_id).map_err(native_error)?;
                            Ok(BackendResponse::Download(DownloadResult {
                                download_ids: engine.download_ids().map_err(native_error)?,
                            }))
                        }
                    }
                }
                (operation, _) => Err(BrowserBackendError::UnsupportedOperation {
                    operation: operation_name(operation).into(),
                    reason: "native engine does not implement this operation".into(),
                }),
            }
        })
    }
}

fn project_native_target(
    engine: &NativeEngine,
    target_id: &str,
    opener_id: Option<String>,
    active: bool,
) -> Result<PageTargetInfo, BrowserBackendError> {
    let context = engine.context().map_err(native_error)?;
    let snapshot = engine.snapshot().map_err(native_error)?;
    Ok(PageTargetInfo {
        id: target_id.to_owned(),
        url: redact_diagnostic_url(&context.url),
        title: redact_diagnostic_text(&snapshot.title),
        opener_id,
        active,
    })
}

fn capture_native_frame_surface(
    engine: &NativeEngine,
    frames: &NativeFrameState,
    frame_id: &str,
) -> Result<NativeSurface, BrowserBackendError> {
    capture_native_frame_surface_with_viewport(engine, frames, frame_id, None)
}

fn full_page_capture_viewport(
    layout: &NativeLayoutSnapshot,
) -> Result<Viewport, BrowserBackendError> {
    let width = layout.viewport.width;
    let height = layout.content_height.max(layout.viewport.height);
    if width == 0
        || height == 0
        || width > NATIVE_CAPTURE_MAX_AXIS
        || height > NATIVE_CAPTURE_MAX_AXIS
    {
        return Err(BrowserBackendError::InvalidConfiguration {
            field: "native full-page capture".into(),
            reason: format!(
                "document dimensions must fit the {NATIVE_CAPTURE_MAX_AXIS}-pixel axis budget"
            ),
        });
    }
    let viewport = Viewport {
        width,
        height,
        device_scale_factor_milli: layout.viewport.device_scale_factor_milli,
    };
    viewport.validate().map_err(native_error)?;
    Ok(viewport)
}

fn native_capture_rect(
    clip: VisualClip,
) -> Result<super::native_engine::NativeRect, BrowserBackendError> {
    for value in [clip.x, clip.y, clip.width, clip.height] {
        if !value.is_finite() {
            return Err(BrowserBackendError::InvalidConfiguration {
                field: "native capture clip".into(),
                reason: "clip values must be finite".into(),
            });
        }
    }
    if clip.x < 0.0 || clip.y < 0.0 || clip.width <= 0.0 || clip.height <= 0.0 {
        return Err(BrowserBackendError::InvalidConfiguration {
            field: "native capture clip".into(),
            reason: "clip must have a non-negative origin and positive size".into(),
        });
    }
    let right = (clip.x + clip.width).ceil();
    let bottom = (clip.y + clip.height).ceil();
    let x = clip.x.floor();
    let y = clip.y.floor();
    if x > f64::from(NATIVE_CAPTURE_MAX_AXIS)
        || y > f64::from(NATIVE_CAPTURE_MAX_AXIS)
        || right > f64::from(NATIVE_CAPTURE_MAX_AXIS)
        || bottom > f64::from(NATIVE_CAPTURE_MAX_AXIS)
    {
        return Err(BrowserBackendError::InvalidConfiguration {
            field: "native capture clip".into(),
            reason: format!("clip must fit the {NATIVE_CAPTURE_MAX_AXIS}-pixel axis budget"),
        });
    }
    let x = x as u32;
    let y = y as u32;
    let right = right as u32;
    let bottom = bottom as u32;
    let width = right.saturating_sub(x);
    let height = bottom.saturating_sub(y);
    let pixels = usize::try_from(width)
        .ok()
        .and_then(|width| {
            usize::try_from(height)
                .ok()
                .and_then(|height| width.checked_mul(height))
        })
        .unwrap_or(usize::MAX);
    if pixels > NATIVE_CAPTURE_MAX_PIXELS {
        return Err(BrowserBackendError::InvalidConfiguration {
            field: "native capture clip".into(),
            reason: "clip exceeds the native 4-megapixel surface budget".into(),
        });
    }
    Ok(super::native_engine::NativeRect {
        x,
        y,
        width,
        height,
    })
}

fn capture_native_frame_surface_with_viewport(
    engine: &NativeEngine,
    frames: &NativeFrameState,
    frame_id: &str,
    root_viewport: Option<Viewport>,
) -> Result<NativeSurface, BrowserBackendError> {
    capture_native_frame_surface_at_depth(engine, frames, frame_id, 0, root_viewport)
}

fn capture_native_frame_surface_at_depth(
    engine: &NativeEngine,
    frames: &NativeFrameState,
    frame_id: &str,
    depth: usize,
    root_viewport: Option<Viewport>,
) -> Result<NativeSurface, BrowserBackendError> {
    if depth >= NATIVE_MAX_FRAMES {
        return Err(BrowserBackendError::SelectionFailed {
            reason: "native frame surface composition exceeded its bounded depth".into(),
        });
    }
    let (mut surface, layout) = match (depth, root_viewport) {
        (0, Some(viewport)) => (
            engine
                .rasterize_at_viewport(viewport)
                .map_err(native_error)?,
            engine
                .layout_at_viewport(viewport, NativePoint { x: 0, y: 0 })
                .map_err(native_error)?,
        ),
        _ => (
            engine.rasterize().map_err(native_error)?,
            engine.layout().map_err(native_error)?,
        ),
    };
    let mut children = frames
        .parked
        .iter()
        .filter(|(_, frame)| frame.parent_id.as_deref() == Some(frame_id))
        .filter_map(|(child_id, frame)| {
            let owner_node_index = frame.owner_node_index?;
            let (box_order, owner_node_id) = layout
                .boxes
                .iter()
                .enumerate()
                .find(|(_, layout_box)| layout_box.node_id.index() == owner_node_index)
                .map(|(order, layout_box)| (order, layout_box.node_id))?;
            let (destination, source_offset) = layout.viewport_projection_for(owner_node_id)?;
            Some((box_order, child_id.clone(), destination, source_offset))
        })
        .collect::<Vec<_>>();
    children.sort_by_key(|(box_order, child_id, _, _)| (*box_order, child_id.clone()));

    for (_, child_id, destination, source_offset) in children {
        let Some(child) = frames.parked.get(&child_id) else {
            continue;
        };
        let child_engine = try_lock_native_engine_owner(
            &child.engine,
            BackendOperation::Capture,
            "native child frame",
        )?;
        let child_surface = capture_native_frame_surface_at_depth(
            &child_engine,
            frames,
            &child_id,
            depth.saturating_add(1),
            None,
        )?;
        surface
            .composite_child(&child_surface, destination, source_offset)
            .map_err(native_error)?;
    }
    Ok(surface)
}

fn find_native_point_frame(
    frames: &NativeFrameState,
    frame_id: &str,
    engine: &NativeEngine,
    x: i64,
    y: i64,
    depth: usize,
) -> Result<Option<(String, i64, i64)>, BrowserBackendError> {
    if depth >= NATIVE_MAX_FRAMES {
        return Err(BrowserBackendError::SelectionFailed {
            reason: "native point routing exceeded its bounded frame depth".into(),
        });
    }
    let layout = engine.layout().map_err(native_error)?;
    let hit = engine.hit_test(x, y).map_err(native_error)?;
    let point = NativePoint {
        x: u32::try_from(x).map_err(|_| BrowserBackendError::InvalidConfiguration {
            field: "point target".into(),
            reason: "point coordinates must be unsigned integers".into(),
        })?,
        y: u32::try_from(y).map_err(|_| BrowserBackendError::InvalidConfiguration {
            field: "point target".into(),
            reason: "point coordinates must be unsigned integers".into(),
        })?,
    };
    let mut candidates = Vec::new();
    for (child_id, frame) in &frames.parked {
        if frame.parent_id.as_deref() != Some(frame_id) {
            continue;
        }
        let Some(owner_node_index) = frame.owner_node_index else {
            continue;
        };
        for (order, layout_box) in layout.boxes.iter().enumerate() {
            if layout_box.node_id.index() != owner_node_index || !layout_box.pointer_events {
                continue;
            }
            let Some((destination, source_offset)) =
                layout.viewport_projection_for(layout_box.node_id)
            else {
                continue;
            };
            if destination.width == 0 || destination.height == 0 || !destination.contains(point) {
                continue;
            }
            candidates.push((
                layout_box.z_index,
                layout_box.depth,
                order,
                child_id.clone(),
                layout_box.node_id,
                destination,
                source_offset,
            ));
        }
    }
    candidates.sort_by_key(|(z_index, box_depth, order, child_id, _, _, _)| {
        (*z_index, *box_depth, *order, child_id.clone())
    });

    for (_, _, _, child_id, owner_node_id, destination, source_offset) in
        candidates.into_iter().rev()
    {
        let is_owner_hit = match hit {
            Some(hit_node) => engine
                .is_descendant_or_self(hit_node, owner_node_id)
                .map_err(native_error)?,
            None => false,
        };
        if !is_owner_hit {
            continue;
        }
        let local_x =
            i64::from(source_offset.x).saturating_add(x.saturating_sub(i64::from(destination.x)));
        let local_y =
            i64::from(source_offset.y).saturating_add(y.saturating_sub(i64::from(destination.y)));
        let child =
            frames
                .parked
                .get(&child_id)
                .ok_or_else(|| BrowserBackendError::SelectionFailed {
                    reason: "native point target child disappeared during hit testing".into(),
                })?;
        let child_engine = try_lock_native_engine_owner(
            &child.engine,
            BackendOperation::Action,
            "native point target frame",
        )?;
        if let Some(target) = find_native_point_frame(
            frames,
            &child_id,
            &child_engine,
            local_x,
            local_y,
            depth.saturating_add(1),
        )? {
            return Ok(Some(target));
        }
        return Ok(Some((child_id, local_x, local_y)));
    }
    Ok(None)
}

fn native_window_name(name: &str) -> Option<String> {
    (!name.is_empty()).then(|| name.to_owned())
}

fn native_popup_name(target: &str) -> Option<String> {
    if target.is_empty()
        || matches!(
            target.to_ascii_lowercase().as_str(),
            "_blank" | "_self" | "_parent" | "_top" | "_unfencedtop"
        )
    {
        None
    } else {
        Some(target.to_owned())
    }
}

fn validate_native_popup_name(name: &str) -> Result<(), BrowserBackendError> {
    if name.is_empty() {
        return Err(BrowserBackendError::InvalidConfiguration {
            field: "popup target name".into(),
            reason: "must not be empty".into(),
        });
    }
    if name.len() > crate::browser_backend::MAX_BACKEND_ID_BYTES {
        return Err(BrowserBackendError::InvalidConfiguration {
            field: "popup target name".into(),
            reason: format!(
                "must be at most {} UTF-8 bytes",
                crate::browser_backend::MAX_BACKEND_ID_BYTES
            ),
        });
    }
    if !name.is_char_boundary(name.len()) || name.chars().any(char::is_control) {
        return Err(BrowserBackendError::InvalidConfiguration {
            field: "popup target name".into(),
            reason: "must be valid UTF-8 without control characters".into(),
        });
    }
    Ok(())
}

fn native_message_target_origin_matches(
    source_origin: &str,
    target_origin: &str,
    destination_origin: &str,
) -> Result<bool, BrowserBackendError> {
    if target_origin == "*" {
        return Ok(true);
    }
    if target_origin == "/" {
        return Ok(source_origin != "null" && source_origin == destination_origin);
    }
    let parsed =
        url::Url::parse(target_origin).map_err(|_| BrowserBackendError::InvalidConfiguration {
            field: "postMessage target origin".into(),
            reason: "must be *, /, or a valid HTTP(S) origin".into(),
        })?;
    if !matches!(parsed.scheme(), "http" | "https")
        || parsed.host_str().is_none()
        || parsed.path() != "/"
        || parsed.query().is_some()
        || parsed.fragment().is_some()
    {
        return Err(BrowserBackendError::InvalidConfiguration {
            field: "postMessage target origin".into(),
            reason: "must be *, /, or a serialized HTTP(S) origin".into(),
        });
    }
    let canonical = super::native_engine::NativeOrigin::from_url(&parsed)
        .map_err(native_error)?
        .serialized();
    Ok(canonical == destination_origin)
}

type NativeQueuedBrowserEffects = (
    Vec<NativePopupRequest>,
    Vec<NativePostMessageRequest>,
    Vec<NativeWindowCloseRequest>,
    Vec<NativeWindowNavigationRequest>,
    Vec<NativeServiceWorkerOpenWindowRequest>,
    Vec<NativeServiceWorkerClientMessage>,
    Vec<NativeWorkerCoordinatorEffect>,
);

fn take_shared_worker_page_messages(
    coordinator: &mut NativeSharedWorkerCoordinator,
) -> Vec<NativeWorkerCoordinatorEffect> {
    let mut effects = Vec::new();
    for message in coordinator.registry.take_message_port_messages() {
        let Some(route) = coordinator.page_ports.get(&message.bridge_key).cloned() else {
            continue;
        };
        if message.close {
            coordinator.page_ports.remove(&message.bridge_key);
        } else {
            for transfer in &message.transfer_ports {
                coordinator
                    .page_ports
                    .insert(transfer.bridge_key.clone(), route.clone());
            }
        }
        effects.push(NativeWorkerCoordinatorEffect::SharedWorkerMessage(
            NativePageMessagePortCommand {
                bridge_key: message.bridge_key,
                data: message.data,
                close: message.close,
                transfer_ports: message.transfer_ports,
                object_urls: message.object_urls,
                source_context_id: route.context_id,
                source_frame_id: route.frame_id,
            },
        ));
    }
    effects
}

const NATIVE_SHARED_WORKER_EVENTSOURCE_CHUNK_BYTES: usize = 16 * 1024;
const NATIVE_SHARED_WORKER_EVENTSOURCE_MAX_RESPONSE_CHUNK_BYTES: usize = 1024 * 1024;
const NATIVE_SHARED_WORKER_EVENTSOURCE_OPEN_TIMEOUT: std::time::Duration =
    std::time::Duration::from_secs(30);
const NATIVE_SHARED_WORKER_WEBSOCKET_EVENT_QUEUE: usize = 16;
const NATIVE_SHARED_WORKER_WEBSOCKET_COMMAND_QUEUE: usize = 1;
const NATIVE_SHARED_WORKER_WEBSOCKET_COMMAND_TIMEOUT: std::time::Duration =
    std::time::Duration::from_secs(10);

async fn send_shared_worker_event_source_stream_event(
    sender: &tokio::sync::mpsc::Sender<NativeSharedWorkerEventSourceStreamEvent>,
    notify: &tokio::sync::Notify,
    cancel: &mut tokio::sync::watch::Receiver<bool>,
    event: NativeSharedWorkerEventSourceStreamEvent,
) -> bool {
    if *cancel.borrow() {
        return false;
    }
    let sent = tokio::select! {
        _ = cancel.changed() => return false,
        result = sender.send(event) => result.is_ok(),
    };
    if sent {
        notify.notify_one();
    }
    sent
}

fn spawn_shared_worker_event_source_reader(
    coordinator: &NativeSharedWorkerCoordinator,
    worker_id: u32,
    source_id: u32,
    response: reqwest::Response,
    mut cancel: tokio::sync::watch::Receiver<bool>,
) {
    let sender = coordinator.event_source_stream_sender.clone();
    let notify = Arc::clone(&coordinator.event_notify);
    tokio::spawn(async move {
        let mut response = response;
        loop {
            let chunk = tokio::select! {
                _ = cancel.changed() => return,
                result = response.chunk() => result,
            };
            match chunk {
                Ok(Some(bytes)) => {
                    if bytes.len() > NATIVE_SHARED_WORKER_EVENTSOURCE_MAX_RESPONSE_CHUNK_BYTES {
                        let event = NativeSharedWorkerEventSourceStreamEvent::Error {
                            worker_id,
                            source_id,
                            message: "EventSource response chunk exceeded its bounded limit".into(),
                        };
                        let _ = send_shared_worker_event_source_stream_event(
                            &sender,
                            &notify,
                            &mut cancel,
                            event,
                        )
                        .await;
                        return;
                    }
                    for chunk in bytes.chunks(NATIVE_SHARED_WORKER_EVENTSOURCE_CHUNK_BYTES) {
                        if !send_shared_worker_event_source_stream_event(
                            &sender,
                            &notify,
                            &mut cancel,
                            NativeSharedWorkerEventSourceStreamEvent::Chunk {
                                worker_id,
                                source_id,
                                bytes: chunk.to_vec(),
                            },
                        )
                        .await
                        {
                            return;
                        }
                    }
                }
                Ok(None) => {
                    let _ = send_shared_worker_event_source_stream_event(
                        &sender,
                        &notify,
                        &mut cancel,
                        NativeSharedWorkerEventSourceStreamEvent::End {
                            worker_id,
                            source_id,
                        },
                    )
                    .await;
                    return;
                }
                Err(error) => {
                    let message = error.to_string().chars().take(2048).collect();
                    let _ = send_shared_worker_event_source_stream_event(
                        &sender,
                        &notify,
                        &mut cancel,
                        NativeSharedWorkerEventSourceStreamEvent::Error {
                            worker_id,
                            source_id,
                            message,
                        },
                    )
                    .await;
                    return;
                }
            }
        }
    });
}

fn schedule_shared_worker_event_source_reconnect(
    coordinator: &mut NativeSharedWorkerCoordinator,
    worker_id: u32,
    source_id: u32,
) -> bool {
    let Some(source) = coordinator.event_sources.get_mut(&(worker_id, source_id)) else {
        return false;
    };
    if source.reconnects >= MAX_NATIVE_EVENTSOURCE_RECONNECTS {
        return false;
    }
    source.reconnects = source.reconnects.saturating_add(1);
    let delay = source.parser.retry.min(NATIVE_EVENTSOURCE_MAX_RETRY);
    let mut cancel = source.cancel.subscribe();
    let sender = coordinator.event_source_stream_sender.clone();
    let notify = Arc::clone(&coordinator.event_notify);
    tokio::spawn(async move {
        tokio::select! {
            _ = tokio::time::sleep(delay) => {},
            _ = cancel.changed() => return,
        }
        let _ = send_shared_worker_event_source_stream_event(
            &sender,
            &notify,
            &mut cancel,
            NativeSharedWorkerEventSourceStreamEvent::Reconnect {
                worker_id,
                source_id,
            },
        )
        .await;
    });
    true
}

async fn dispatch_shared_worker_event_source_event(
    coordinator: &mut NativeSharedWorkerCoordinator,
    worker_id: u32,
    source_id: u32,
    payload: serde_json::Value,
    csp_violations: &[NativeCspViolation],
) -> Result<(), NativeEngineError> {
    let NativeSharedWorkerCoordinator {
        registry, loader, ..
    } = coordinator;
    registry
        .dispatch_event_source_event(worker_id, source_id, &payload, csp_violations, loader)
        .await
}

async fn open_shared_worker_event_source(
    coordinator: &mut NativeSharedWorkerCoordinator,
    worker_id: u32,
    source_id: u32,
) -> Result<(), NativeEngineError> {
    let Some(source) = coordinator.event_sources.get(&(worker_id, source_id)) else {
        return Ok(());
    };
    let worker_url = source.worker_url.clone();
    let href = source.href.clone();
    let with_credentials = source.with_credentials;
    let last_event_id = source.parser.last_event_id.clone();
    let retry = source.parser.retry;
    let opened = match tokio::time::timeout(
        NATIVE_SHARED_WORKER_EVENTSOURCE_OPEN_TIMEOUT,
        coordinator.loader.open_event_source_async(
            &worker_url,
            &href,
            with_credentials,
            &last_event_id,
        ),
    )
    .await
    {
        Ok(opened) => opened,
        Err(_) => Err(NativeEngineError::Network {
            operation: "SharedWorker EventSource open".into(),
            reason: "EventSource connection timed out".into(),
        }),
    };
    let csp_violations = coordinator.loader.take_csp_violations();
    match opened {
        Ok((url, response)) => {
            let origin = url.origin().ascii_serialization();
            let cancel =
                if let Some(source) = coordinator.event_sources.get_mut(&(worker_id, source_id)) {
                    source.origin = origin.clone();
                    source.parser = NativeEventSourceParser::with_state(last_event_id, retry);
                    source.reconnects = 0;
                    Some(source.cancel.subscribe())
                } else {
                    None
                };
            if let Some(cancel) = cancel {
                spawn_shared_worker_event_source_reader(
                    coordinator,
                    worker_id,
                    source_id,
                    response,
                    cancel,
                );
            }
            dispatch_shared_worker_event_source_event(
                coordinator,
                worker_id,
                source_id,
                serde_json::json!({"type": "open", "origin": origin}),
                &csp_violations,
            )
            .await?;
        }
        Err(error) => {
            let message = error.to_string().chars().take(2048).collect::<String>();
            dispatch_shared_worker_event_source_event(
                coordinator,
                worker_id,
                source_id,
                serde_json::json!({"type": "error", "message": message}),
                &csp_violations,
            )
            .await?;
            if !schedule_shared_worker_event_source_reconnect(coordinator, worker_id, source_id) {
                dispatch_shared_worker_event_source_event(
                    coordinator,
                    worker_id,
                    source_id,
                    serde_json::json!({"type": "close"}),
                    &[],
                )
                .await?;
                coordinator.close_event_source(worker_id, source_id);
            }
        }
    }
    Ok(())
}

async fn process_shared_worker_network_commands(
    coordinator: &mut NativeSharedWorkerCoordinator,
) -> Result<(), NativeEngineError> {
    let mut event_source_pending =
        VecDeque::from(coordinator.registry.take_event_source_commands());
    let mut websocket_pending = VecDeque::from(coordinator.registry.take_websocket_commands());
    let mut processed = 0usize;
    loop {
        let process_event_source = !event_source_pending.is_empty();
        if !process_event_source && websocket_pending.is_empty() {
            break;
        }
        processed = processed.saturating_add(1);
        if processed > MAX_NATIVE_WORKER_MESSAGES {
            return Err(NativeEngineError::limit(
                "native SharedWorker network commands",
                MAX_NATIVE_WORKER_MESSAGES,
                processed,
            ));
        }
        if process_event_source {
            process_one_shared_worker_event_source_command(
                coordinator,
                event_source_pending
                    .pop_front()
                    .expect("pending EventSource command"),
            )
            .await?;
        } else {
            process_one_shared_worker_websocket_command(
                coordinator,
                websocket_pending
                    .pop_front()
                    .expect("pending WebSocket command"),
            )
            .await?;
        }
        event_source_pending.extend(coordinator.registry.take_event_source_commands());
        websocket_pending.extend(coordinator.registry.take_websocket_commands());
    }
    Ok(())
}

async fn process_one_shared_worker_event_source_command(
    coordinator: &mut NativeSharedWorkerCoordinator,
    request: NativeWorkerEventSourceCommand,
) -> Result<(), NativeEngineError> {
    let NativeWorkerEventSourceCommand {
        worker_id,
        worker_url,
        command,
    } = request;
    match command {
        NativeScriptCommand::EventSourceOpen {
            source_id,
            href,
            with_credentials,
            worker_id: Some(command_worker_id),
        } => {
            if command_worker_id != worker_id {
                return Err(NativeEngineError::invalid(
                    "native SharedWorker EventSource command",
                    "EventSource command worker id does not match its owner",
                ));
            }
            if coordinator
                .event_sources
                .contains_key(&(worker_id, source_id))
            {
                return Err(NativeEngineError::Network {
                    operation: "SharedWorker EventSource open".into(),
                    reason: "EventSource identifier is already active".into(),
                });
            }
            if coordinator.event_sources.len() >= MAX_NATIVE_EVENTSOURCE_CONNECTIONS {
                return Err(NativeEngineError::limit(
                    "native SharedWorker EventSource connections",
                    MAX_NATIVE_EVENTSOURCE_CONNECTIONS,
                    coordinator.event_sources.len().saturating_add(1),
                ));
            }
            let (cancel, _) = tokio::sync::watch::channel(false);
            coordinator.event_sources.insert(
                (worker_id, source_id),
                NativeSharedWorkerEventSourceState {
                    worker_url,
                    href,
                    with_credentials,
                    origin: String::new(),
                    parser: NativeEventSourceParser::with_state(
                        String::new(),
                        NATIVE_EVENTSOURCE_INITIAL_RETRY,
                    ),
                    reconnects: 0,
                    cancel,
                },
            );
            open_shared_worker_event_source(coordinator, worker_id, source_id).await?;
        }
        NativeScriptCommand::EventSourceClose {
            source_id,
            worker_id: Some(command_worker_id),
        } => {
            if command_worker_id != worker_id {
                return Err(NativeEngineError::invalid(
                    "native SharedWorker EventSource command",
                    "EventSource command worker id does not match its owner",
                ));
            }
            coordinator.close_event_source(worker_id, source_id);
        }
        _ => {
            return Err(NativeEngineError::invalid(
                "native SharedWorker EventSource command",
                "command is not a worker-owned EventSource operation",
            ));
        }
    }
    Ok(())
}

async fn process_one_shared_worker_websocket_command(
    coordinator: &mut NativeSharedWorkerCoordinator,
    request: NativeWorkerWebSocketCommand,
) -> Result<(), NativeEngineError> {
    let NativeWorkerWebSocketCommand {
        worker_id,
        worker_url,
        command,
    } = request;
    match command {
        NativeScriptCommand::WebSocketOpen {
            socket_id,
            href,
            protocols,
            worker_id: Some(command_worker_id),
        } => {
            if command_worker_id != worker_id {
                return Err(NativeEngineError::invalid(
                    "native SharedWorker WebSocket command",
                    "WebSocket command worker id does not match its owner",
                ));
            }
            if coordinator
                .web_sockets
                .contains_key(&(worker_id, socket_id))
            {
                return Err(NativeEngineError::Network {
                    operation: "SharedWorker WebSocket open".into(),
                    reason: "WebSocket identifier is already active".into(),
                });
            }
            if coordinator.web_sockets.len() >= MAX_NATIVE_WEBSOCKET_EVENTS {
                return Err(NativeEngineError::limit(
                    "native SharedWorker WebSocket connections",
                    MAX_NATIVE_WEBSOCKET_EVENTS,
                    coordinator.web_sockets.len().saturating_add(1),
                ));
            }
            validate_websocket_protocols(&protocols)?;
            open_shared_worker_websocket(
                coordinator,
                worker_id,
                socket_id,
                &worker_url,
                &href,
                &protocols,
            )
            .await?;
        }
        NativeScriptCommand::WebSocketSend {
            socket_id,
            data,
            data_base64,
            worker_id: Some(command_worker_id),
        } => {
            if command_worker_id != worker_id {
                return Err(NativeEngineError::invalid(
                    "native SharedWorker WebSocket command",
                    "WebSocket command worker id does not match its owner",
                ));
            }
            let message = match (data, data_base64) {
                (Some(data), None) => {
                    if data.len() > MAX_NATIVE_WEBSOCKET_MESSAGE_BYTES {
                        return Err(NativeEngineError::limit(
                            "native SharedWorker WebSocket text message",
                            MAX_NATIVE_WEBSOCKET_MESSAGE_BYTES,
                            data.len(),
                        ));
                    }
                    Message::Text(data.into())
                }
                (None, Some(data_base64)) => {
                    let data = base64::engine::general_purpose::STANDARD
                        .decode(data_base64)
                        .map_err(|_| {
                            NativeEngineError::invalid(
                                "native SharedWorker WebSocket binary message",
                                "must be valid base64",
                            )
                        })?;
                    if data.len() > MAX_NATIVE_WEBSOCKET_MESSAGE_BYTES {
                        return Err(NativeEngineError::limit(
                            "native SharedWorker WebSocket binary message",
                            MAX_NATIVE_WEBSOCKET_MESSAGE_BYTES,
                            data.len(),
                        ));
                    }
                    Message::Binary(data.into())
                }
                _ => {
                    return Err(NativeEngineError::invalid(
                        "native SharedWorker WebSocket message",
                        "must contain exactly one text or binary payload",
                    ));
                }
            };
            let connection = coordinator
                .web_sockets
                .get(&(worker_id, socket_id))
                .ok_or_else(|| NativeEngineError::Network {
                    operation: "SharedWorker WebSocket send".into(),
                    reason: "WebSocket is not open".into(),
                })?;
            match tokio::time::timeout(
                NATIVE_SHARED_WORKER_WEBSOCKET_COMMAND_TIMEOUT,
                connection
                    .command_sender
                    .send(NativeSharedWorkerWebSocketCommand::Send(message)),
            )
            .await
            {
                Ok(Ok(())) | Ok(Err(_)) => {}
                Err(_) => {
                    return Err(NativeEngineError::Network {
                        operation: "SharedWorker WebSocket send".into(),
                        reason: "outgoing WebSocket queue remained blocked".into(),
                    });
                }
            }
        }
        NativeScriptCommand::WebSocketClose {
            socket_id,
            code,
            reason,
            worker_id: Some(command_worker_id),
        } => {
            if command_worker_id != worker_id {
                return Err(NativeEngineError::invalid(
                    "native SharedWorker WebSocket command",
                    "WebSocket command worker id does not match its owner",
                ));
            }
            if code != 1000 && !(3000..=4999).contains(&code) {
                return Err(NativeEngineError::invalid(
                    "native SharedWorker WebSocket close code",
                    "must be 1000 or in the 3000-4999 range",
                ));
            }
            if reason.len() > MAX_NATIVE_WEBSOCKET_CLOSE_REASON_BYTES {
                return Err(NativeEngineError::limit(
                    "native SharedWorker WebSocket close reason",
                    MAX_NATIVE_WEBSOCKET_CLOSE_REASON_BYTES,
                    reason.len(),
                ));
            }
            let connection = coordinator
                .web_sockets
                .get(&(worker_id, socket_id))
                .ok_or_else(|| NativeEngineError::Network {
                    operation: "SharedWorker WebSocket close".into(),
                    reason: "WebSocket identifier is not active".into(),
                })?;
            match tokio::time::timeout(
                NATIVE_SHARED_WORKER_WEBSOCKET_COMMAND_TIMEOUT,
                connection
                    .command_sender
                    .send(NativeSharedWorkerWebSocketCommand::Close { code, reason }),
            )
            .await
            {
                Ok(Ok(())) | Ok(Err(_)) => {}
                Err(_) => {
                    return Err(NativeEngineError::Network {
                        operation: "SharedWorker WebSocket close".into(),
                        reason: "outgoing WebSocket queue remained blocked".into(),
                    });
                }
            }
        }
        _ => {
            return Err(NativeEngineError::invalid(
                "native SharedWorker WebSocket command",
                "command is not a worker-owned WebSocket operation",
            ));
        }
    }
    Ok(())
}

async fn dispatch_shared_worker_websocket_event(
    coordinator: &mut NativeSharedWorkerCoordinator,
    worker_id: u32,
    socket_id: u32,
    event: &NativeWebSocketEvent,
) -> Result<(), NativeEngineError> {
    let NativeSharedWorkerCoordinator {
        registry, loader, ..
    } = coordinator;
    registry
        .dispatch_websocket_event(
            worker_id,
            socket_id,
            &websocket_event_payload(event),
            websocket_event_csp_violations(event),
            loader,
        )
        .await
}

async fn open_shared_worker_websocket(
    coordinator: &mut NativeSharedWorkerCoordinator,
    worker_id: u32,
    socket_id: u32,
    worker_url: &str,
    href: &str,
    protocols: &[String],
) -> Result<(), NativeEngineError> {
    let target = match coordinator.loader.websocket_target(worker_url, href) {
        Ok(target) => target,
        Err(error) => {
            let csp_violations = coordinator.loader.take_csp_violations();
            dispatch_shared_worker_websocket_event(
                coordinator,
                worker_id,
                socket_id,
                &NativeWebSocketEvent::Error {
                    message: error.to_string().chars().take(2048).collect(),
                    csp_violations,
                },
            )
            .await?;
            dispatch_shared_worker_websocket_event(
                coordinator,
                worker_id,
                socket_id,
                &NativeWebSocketEvent::Close {
                    code: 1006,
                    reason: String::new(),
                    was_clean: false,
                },
            )
            .await?;
            return Ok(());
        }
    };
    schedule_native_csp_report_deliveries(target.csp_report_deliveries.clone());
    let origin_url =
        url::Url::parse(worker_url).map_err(|_| NativeEngineError::UnsupportedUrl {
            reason: "SharedWorker WebSocket initiator URL is invalid".into(),
        })?;
    let origin = NativeOrigin::from_url(&origin_url)?;
    let request = match native_websocket_request(&target, &origin, protocols) {
        Ok(request) => request,
        Err(error) => {
            dispatch_shared_worker_websocket_event(
                coordinator,
                worker_id,
                socket_id,
                &NativeWebSocketEvent::Error {
                    message: error.to_string().chars().take(2048).collect(),
                    csp_violations: target.csp_violations.clone(),
                },
            )
            .await?;
            dispatch_shared_worker_websocket_event(
                coordinator,
                worker_id,
                socket_id,
                &NativeWebSocketEvent::Close {
                    code: 1006,
                    reason: String::new(),
                    was_clean: false,
                },
            )
            .await?;
            return Ok(());
        }
    };
    let websocket_url = target.url.clone();
    let message_origin = origin.serialized();
    let csp_violations = target.csp_violations.clone();
    let connected =
        tokio::time::timeout(NATIVE_WEBSOCKET_CONNECT_TIMEOUT, connect_async(request)).await;
    let (socket, response) = match connected {
        Ok(Ok(connected)) => connected,
        Ok(Err(tokio_tungstenite::tungstenite::Error::Http(response))) => {
            let set_cookie_headers = response
                .headers()
                .get_all(tokio_tungstenite::tungstenite::http::header::SET_COOKIE)
                .iter()
                .filter_map(|value| value.to_str().ok().map(str::to_owned))
                .collect::<Vec<_>>();
            coordinator
                .loader
                .apply_websocket_response_cookies(&websocket_url, &set_cookie_headers)?;
            dispatch_shared_worker_websocket_event(
                coordinator,
                worker_id,
                socket_id,
                &NativeWebSocketEvent::Error {
                    message: format!("HTTP error: {}", response.status()),
                    csp_violations,
                },
            )
            .await?;
            dispatch_shared_worker_websocket_event(
                coordinator,
                worker_id,
                socket_id,
                &NativeWebSocketEvent::Close {
                    code: 1006,
                    reason: String::new(),
                    was_clean: false,
                },
            )
            .await?;
            return Ok(());
        }
        Ok(Err(error)) => {
            dispatch_shared_worker_websocket_event(
                coordinator,
                worker_id,
                socket_id,
                &NativeWebSocketEvent::Error {
                    message: error.to_string().chars().take(2048).collect(),
                    csp_violations,
                },
            )
            .await?;
            dispatch_shared_worker_websocket_event(
                coordinator,
                worker_id,
                socket_id,
                &NativeWebSocketEvent::Close {
                    code: 1006,
                    reason: String::new(),
                    was_clean: false,
                },
            )
            .await?;
            return Ok(());
        }
        Err(_) => {
            dispatch_shared_worker_websocket_event(
                coordinator,
                worker_id,
                socket_id,
                &NativeWebSocketEvent::Error {
                    message: "SharedWorker WebSocket handshake timed out".into(),
                    csp_violations,
                },
            )
            .await?;
            dispatch_shared_worker_websocket_event(
                coordinator,
                worker_id,
                socket_id,
                &NativeWebSocketEvent::Close {
                    code: 1006,
                    reason: String::new(),
                    was_clean: false,
                },
            )
            .await?;
            return Ok(());
        }
    };
    let selected_protocol = response
        .headers()
        .get(tokio_tungstenite::tungstenite::http::header::SEC_WEBSOCKET_PROTOCOL)
        .and_then(|value| value.to_str().ok())
        .unwrap_or_default()
        .to_owned();
    let set_cookie_headers = response
        .headers()
        .get_all(tokio_tungstenite::tungstenite::http::header::SET_COOKIE)
        .iter()
        .filter_map(|value| value.to_str().ok().map(str::to_owned))
        .collect::<Vec<_>>();
    coordinator
        .loader
        .apply_websocket_response_cookies(&websocket_url, &set_cookie_headers)?;

    let (command_sender, command_receiver) =
        tokio::sync::mpsc::channel(NATIVE_SHARED_WORKER_WEBSOCKET_COMMAND_QUEUE);
    let (cancel, cancel_receiver) = tokio::sync::watch::channel(false);
    coordinator.web_sockets.insert(
        (worker_id, socket_id),
        NativeSharedWorkerWebSocketState {
            command_sender,
            cancel,
        },
    );
    spawn_shared_worker_websocket_stream(
        coordinator,
        worker_id,
        socket_id,
        socket,
        command_receiver,
        cancel_receiver,
        message_origin,
    );
    dispatch_shared_worker_websocket_event(
        coordinator,
        worker_id,
        socket_id,
        &NativeWebSocketEvent::Open {
            protocol: selected_protocol,
            csp_violations,
        },
    )
    .await
}

fn spawn_shared_worker_websocket_stream<S>(
    coordinator: &NativeSharedWorkerCoordinator,
    worker_id: u32,
    socket_id: u32,
    socket: tokio_tungstenite::WebSocketStream<S>,
    mut commands: tokio::sync::mpsc::Receiver<NativeSharedWorkerWebSocketCommand>,
    mut cancel: tokio::sync::watch::Receiver<bool>,
    message_origin: String,
) where
    S: tokio::io::AsyncRead + tokio::io::AsyncWrite + Unpin + Send + 'static,
{
    let sender = coordinator.websocket_stream_sender.clone();
    let notify = Arc::clone(&coordinator.event_notify);
    tokio::spawn(async move {
        let (mut sink, mut stream) = socket.split();
        loop {
            tokio::select! {
                _ = cancel.changed() => {
                    let close = shared_worker_websocket_close_frame(1001, "SharedWorker terminated");
                    let _ = tokio::time::timeout(std::time::Duration::from_secs(1), sink.send(close)).await;
                    break;
                }
                command = commands.recv() => {
                    match command {
                        Some(NativeSharedWorkerWebSocketCommand::Send(message)) => {
                            if let Err(error) = sink.send(message).await {
                                if !send_shared_worker_websocket_stream_event(
                                    &sender,
                                    &notify,
                                    &mut cancel,
                                    worker_id,
                                    socket_id,
                                    NativeWebSocketEvent::Error {
                                        message: error.to_string().chars().take(2048).collect(),
                                        csp_violations: Vec::new(),
                                    },
                                ).await {
                                    break;
                                }
                                let _ = send_shared_worker_websocket_stream_event(
                                    &sender,
                                    &notify,
                                    &mut cancel,
                                    worker_id,
                                    socket_id,
                                    NativeWebSocketEvent::Close {
                                        code: 1006,
                                        reason: String::new(),
                                        was_clean: false,
                                    },
                                ).await;
                                break;
                            }
                        }
                        Some(NativeSharedWorkerWebSocketCommand::Close { code, reason }) => {
                            if let Err(error) = sink.send(shared_worker_websocket_close_frame(code, &reason)).await {
                                if !send_shared_worker_websocket_stream_event(
                                    &sender,
                                    &notify,
                                    &mut cancel,
                                    worker_id,
                                    socket_id,
                                    NativeWebSocketEvent::Error {
                                        message: error.to_string().chars().take(2048).collect(),
                                        csp_violations: Vec::new(),
                                    },
                                ).await {
                                    break;
                                }
                                let _ = send_shared_worker_websocket_stream_event(
                                    &sender,
                                    &notify,
                                    &mut cancel,
                                    worker_id,
                                    socket_id,
                                    NativeWebSocketEvent::Close {
                                        code: 1006,
                                        reason: String::new(),
                                        was_clean: false,
                                    },
                                ).await;
                                break;
                            }
                        }
                        None => {
                            let close = shared_worker_websocket_close_frame(1001, "SharedWorker terminated");
                            let _ = sink.send(close).await;
                            break;
                        }
                    }
                }
                frame = stream.next() => {
                    match frame {
                        Some(Ok(Message::Text(data))) if data.len() <= MAX_NATIVE_WEBSOCKET_MESSAGE_BYTES => {
                            if !send_shared_worker_websocket_stream_event(
                                &sender, &notify, &mut cancel, worker_id, socket_id,
                                NativeWebSocketEvent::MessageText {
                                    data: data.to_string(),
                                    origin: message_origin.clone(),
                                },
                            ).await { break; }
                        }
                        Some(Ok(Message::Binary(data))) if data.len() <= MAX_NATIVE_WEBSOCKET_MESSAGE_BYTES => {
                            if !send_shared_worker_websocket_stream_event(
                                &sender, &notify, &mut cancel, worker_id, socket_id,
                                NativeWebSocketEvent::MessageBinary {
                                    data: data.to_vec(),
                                    origin: message_origin.clone(),
                                },
                            ).await { break; }
                        }
                        Some(Ok(Message::Text(_))) | Some(Ok(Message::Binary(_))) => {
                            let _ = send_shared_worker_websocket_stream_event(
                                &sender, &notify, &mut cancel, worker_id, socket_id,
                                NativeWebSocketEvent::Error {
                                    message: "SharedWorker WebSocket message exceeds its limit".into(),
                                    csp_violations: Vec::new(),
                                },
                            ).await;
                            let _ = send_shared_worker_websocket_stream_event(
                                &sender, &notify, &mut cancel, worker_id, socket_id,
                                NativeWebSocketEvent::Close {
                                    code: 1006, reason: String::new(), was_clean: false,
                                },
                            ).await;
                            break;
                        }
                        Some(Ok(Message::Ping(data))) => {
                            if let Err(error) = sink.send(Message::Pong(data)).await {
                                let _ = send_shared_worker_websocket_stream_event(
                                    &sender, &notify, &mut cancel, worker_id, socket_id,
                                    NativeWebSocketEvent::Error {
                                        message: error.to_string().chars().take(2048).collect(),
                                        csp_violations: Vec::new(),
                                    },
                                ).await;
                                let _ = send_shared_worker_websocket_stream_event(
                                    &sender, &notify, &mut cancel, worker_id, socket_id,
                                    NativeWebSocketEvent::Close {
                                        code: 1006, reason: String::new(), was_clean: false,
                                    },
                                ).await;
                                break;
                            }
                        }
                        Some(Ok(Message::Pong(_))) | Some(Ok(Message::Frame(_))) => {}
                        Some(Ok(Message::Close(frame))) => {
                            let (code, reason) = frame.map(|frame| {
                                (u16::from(frame.code), frame.reason.to_string())
                            }).unwrap_or((1005, String::new()));
                            let response = if code == 1005 {
                                Message::Close(None)
                            } else {
                                shared_worker_websocket_close_frame(code, &reason)
                            };
                            let _ = sink.send(response).await;
                            let _ = send_shared_worker_websocket_stream_event(
                                &sender, &notify, &mut cancel, worker_id, socket_id,
                                NativeWebSocketEvent::Close {
                                    code, reason, was_clean: true,
                                },
                            ).await;
                            break;
                        }
                        Some(Err(error)) => {
                            let _ = send_shared_worker_websocket_stream_event(
                                &sender, &notify, &mut cancel, worker_id, socket_id,
                                NativeWebSocketEvent::Error {
                                    message: error.to_string().chars().take(2048).collect(),
                                    csp_violations: Vec::new(),
                                },
                            ).await;
                            let _ = send_shared_worker_websocket_stream_event(
                                &sender, &notify, &mut cancel, worker_id, socket_id,
                                NativeWebSocketEvent::Close {
                                    code: 1006, reason: String::new(), was_clean: false,
                                },
                            ).await;
                            break;
                        }
                        None => {
                            let _ = send_shared_worker_websocket_stream_event(
                                &sender, &notify, &mut cancel, worker_id, socket_id,
                                NativeWebSocketEvent::Close {
                                    code: 1006, reason: String::new(), was_clean: false,
                                },
                            ).await;
                            break;
                        }
                    }
                }
            }
        }
    });
}

fn shared_worker_websocket_close_frame(code: u16, reason: &str) -> Message {
    Message::Close(Some(tokio_tungstenite::tungstenite::protocol::CloseFrame {
        code: tokio_tungstenite::tungstenite::protocol::frame::coding::CloseCode::from(code),
        reason: reason.to_owned().into(),
    }))
}

async fn send_shared_worker_websocket_stream_event(
    sender: &tokio::sync::mpsc::Sender<NativeSharedWorkerWebSocketStreamEvent>,
    notify: &tokio::sync::Notify,
    cancel: &mut tokio::sync::watch::Receiver<bool>,
    worker_id: u32,
    socket_id: u32,
    event: NativeWebSocketEvent,
) -> bool {
    if *cancel.borrow() {
        return false;
    }
    let sent = tokio::select! {
        _ = cancel.changed() => return false,
        result = sender.send(NativeSharedWorkerWebSocketStreamEvent::Event {
            worker_id,
            socket_id,
            event,
        }) => result.is_ok(),
    };
    if sent {
        notify.notify_one();
    }
    sent
}

async fn dispatch_shared_worker_websocket_stream_event(
    coordinator: &mut NativeSharedWorkerCoordinator,
    stream_event: NativeSharedWorkerWebSocketStreamEvent,
) -> Result<(), NativeEngineError> {
    let NativeSharedWorkerWebSocketStreamEvent::Event {
        worker_id,
        socket_id,
        event,
    } = stream_event;
    let terminal = matches!(&event, NativeWebSocketEvent::Close { .. });
    dispatch_shared_worker_websocket_event(coordinator, worker_id, socket_id, &event).await?;
    process_shared_worker_network_commands(coordinator).await?;
    if terminal {
        coordinator.close_websocket(worker_id, socket_id);
    }
    Ok(())
}

async fn dispatch_shared_worker_event_source_error(
    coordinator: &mut NativeSharedWorkerCoordinator,
    worker_id: u32,
    source_id: u32,
    message: String,
) -> Result<(), NativeEngineError> {
    if !coordinator
        .event_sources
        .contains_key(&(worker_id, source_id))
    {
        return Ok(());
    }
    dispatch_shared_worker_event_source_event(
        coordinator,
        worker_id,
        source_id,
        serde_json::json!({"type": "error", "message": message}),
        &[],
    )
    .await?;
    process_shared_worker_network_commands(coordinator).await?;
    if coordinator
        .event_sources
        .contains_key(&(worker_id, source_id))
        && !schedule_shared_worker_event_source_reconnect(coordinator, worker_id, source_id)
    {
        dispatch_shared_worker_event_source_event(
            coordinator,
            worker_id,
            source_id,
            serde_json::json!({"type": "close"}),
            &[],
        )
        .await?;
        process_shared_worker_network_commands(coordinator).await?;
        coordinator.close_event_source(worker_id, source_id);
    }
    Ok(())
}

async fn dispatch_shared_worker_event_source_stream_event(
    coordinator: &mut NativeSharedWorkerCoordinator,
    event: NativeSharedWorkerEventSourceStreamEvent,
) -> Result<(), NativeEngineError> {
    match event {
        NativeSharedWorkerEventSourceStreamEvent::Chunk {
            worker_id,
            source_id,
            bytes,
        } => {
            let parsed = {
                let Some(source) = coordinator.event_sources.get_mut(&(worker_id, source_id))
                else {
                    return Ok(());
                };
                (
                    parse_event_source_chunk(&mut source.parser, &bytes),
                    source.origin.clone(),
                )
            };
            let (messages, origin) = match parsed {
                (Ok(messages), origin) => (messages, origin),
                (Err(error), _) => {
                    dispatch_shared_worker_event_source_error(
                        coordinator,
                        worker_id,
                        source_id,
                        error.to_string().chars().take(2048).collect(),
                    )
                    .await?;
                    return Ok(());
                }
            };
            if messages.len() > MAX_NATIVE_WORKER_MESSAGES {
                return Err(NativeEngineError::limit(
                    "native SharedWorker EventSource events per chunk",
                    MAX_NATIVE_WORKER_MESSAGES,
                    messages.len(),
                ));
            }
            for message in messages {
                dispatch_shared_worker_event_source_event(
                    coordinator,
                    worker_id,
                    source_id,
                    serde_json::json!({
                        "type": "message",
                        "event": message.event,
                        "data": message.data,
                        "lastEventId": message.last_event_id,
                        "origin": origin.clone(),
                    }),
                    &[],
                )
                .await?;
                process_shared_worker_network_commands(coordinator).await?;
            }
        }
        NativeSharedWorkerEventSourceStreamEvent::End {
            worker_id,
            source_id,
        } => {
            dispatch_shared_worker_event_source_error(
                coordinator,
                worker_id,
                source_id,
                "EventSource connection ended".into(),
            )
            .await?;
        }
        NativeSharedWorkerEventSourceStreamEvent::Error {
            worker_id,
            source_id,
            message,
        } => {
            dispatch_shared_worker_event_source_error(coordinator, worker_id, source_id, message)
                .await?;
        }
        NativeSharedWorkerEventSourceStreamEvent::Reconnect {
            worker_id,
            source_id,
        } => {
            if coordinator
                .event_sources
                .contains_key(&(worker_id, source_id))
            {
                open_shared_worker_event_source(coordinator, worker_id, source_id).await?;
                process_shared_worker_network_commands(coordinator).await?;
            }
        }
    }
    Ok(())
}

struct NativeFrameRuntimeEffects {
    browser: NativeQueuedBrowserEffects,
    frame_scripts: Vec<NativeFrameScriptRequest>,
    events: Vec<NativeEffect>,
    window_name: String,
}

struct NativeFrameLifecycleEffects {
    frame_id: String,
    runtime: NativeFrameRuntimeEffects,
}

struct NativeFrameLifecycleResult {
    allowed: bool,
    cancelled: bool,
    navigation: Option<NativeNavigationRequest>,
    effects: Vec<NativeFrameLifecycleEffects>,
}

struct NativeFrameNavigationResult {
    runtime: NativeFrameRuntimeEffects,
    lifecycle: NativeFrameLifecycleResult,
    document_replaced: bool,
    outgoing_document_generation: u32,
    destroyed_descendant_frame_ids: Vec<String>,
    replacement_sandboxed_modals: bool,
}

#[derive(Clone)]
struct NativeFrameSelectionState {
    frame_id: String,
    parent_id: Option<String>,
    owner_node_index: Option<u32>,
    sandboxed_modals: bool,
    focused_frame_id: Option<String>,
    discovered_generation: Option<u32>,
}

fn parent_projected_event_kinds(command: &NativeScriptCommand) -> &'static [NativeEventKind] {
    match command {
        NativeScriptCommand::Focus { .. } => &[NativeEventKind::Focus],
        NativeScriptCommand::Blur { .. } => &[NativeEventKind::Blur],
        NativeScriptCommand::Click { .. } => &[NativeEventKind::Click],
        _ => &[],
    }
}

async fn close_native_frame_descendants(
    frames: &mut NativeFrameState,
    frame_id: &str,
) -> Result<(), BrowserBackendError> {
    let descendants = frames.descendant_ids(frame_id);
    let mut first_error = None;
    for descendant in descendants {
        let Some(frame) = frames.parked.remove(&descendant) else {
            continue;
        };
        frames.discovered_documents.remove(&descendant);
        frames
            .observed_frame_owner_removal_sequences
            .retain(|(observed_frame_id, _, _), _| observed_frame_id != &descendant);
        let mut frame_engine = lock_native_engine_owner(&frame.engine).await;
        if frame_engine.lifecycle() == super::native_engine::NativeLifecycleState::Running
            && let Err(error) = frame_engine.close_async().await.map_err(native_error)
        {
            first_error.get_or_insert(error);
        }
    }
    frames.discovered_documents.remove(frame_id);
    frames
        .observed_frame_owner_removal_sequences
        .retain(|(observed_frame_id, _, _), _| observed_frame_id != frame_id);
    first_error.map_or(Ok(()), Err)
}

async fn activate_navigated_frame_if_ancestor(
    frames: &mut NativeFrameState,
    active_engine: &mut NativeEngine,
    frame_id: &str,
) -> Result<(), BrowserBackendError> {
    if !frames.is_descendant(&frames.active_frame_id, frame_id) {
        return close_native_frame_descendants(frames, frame_id).await;
    }
    let descendants = frames.descendant_ids(frame_id);
    let parked =
        frames
            .parked
            .remove(frame_id)
            .ok_or_else(|| BrowserBackendError::SelectionFailed {
                reason: "native navigated ancestor frame disappeared before activation".into(),
            })?;
    let mut navigated_engine = lock_native_engine_owner(&parked.engine).await;
    std::mem::swap(active_engine, &mut navigated_engine);
    let mut first_error = navigated_engine.close_async().await.err().map(native_error);
    for descendant in descendants {
        if let Some(frame) = frames.parked.remove(&descendant) {
            let mut frame_engine = lock_native_engine_owner(&frame.engine).await;
            if frame_engine.lifecycle() == super::native_engine::NativeLifecycleState::Running
                && let Err(error) = frame_engine.close_async().await.map_err(native_error)
            {
                first_error.get_or_insert(error);
            }
        }
        frames.discovered_documents.remove(&descendant);
        frames
            .observed_frame_owner_removal_sequences
            .retain(|(observed_frame_id, _, _), _| observed_frame_id != &descendant);
    }
    frames.discovered_documents.remove(frame_id);
    frames
        .observed_frame_owner_removal_sequences
        .retain(|(observed_frame_id, _, _), _| observed_frame_id != frame_id);
    frames.active_frame_id = frame_id.to_owned();
    frames.active_parent_id = parked.parent_id;
    frames.active_owner_node_index = parked.owner_node_index;
    frames.active_sandboxed_modals = parked.sandboxed_modals;
    frames.focused_frame_id = Some(frame_id.to_owned());
    frames.discovered_generation = None;
    first_error.map_or(Ok(()), Err)
}

fn take_native_browser_effects(
    engine: &mut NativeEngine,
) -> Result<(NativeQueuedBrowserEffects, String), BrowserBackendError> {
    let popups = engine.take_pending_popups();
    let messages = engine.take_pending_post_messages();
    let closes = engine.take_pending_window_closes();
    let navigations = engine.take_pending_window_navigations();
    let service_worker_open_windows = engine.take_pending_service_worker_open_windows();
    let service_worker_client_messages = engine.take_pending_service_worker_client_messages();
    let worker_effects = take_native_worker_coordinator_effects(engine).map_err(native_error)?;
    let window_name = engine.config().window_name.clone();
    Ok((
        (
            popups,
            messages,
            closes,
            navigations,
            service_worker_open_windows,
            service_worker_client_messages,
            worker_effects,
        ),
        window_name,
    ))
}

async fn run_native_async_effect_turn(
    engine: &mut NativeEngine,
    notification: &NativeContentAsyncEffectNotification,
) -> Result<NativeFrameRuntimeEffects, BrowserBackendError> {
    let NativeAsyncEffectTurn {
        sequence,
        context_id,
        frame_id,
        event_effects,
        frame_scripts,
    } = engine
        .dispatch_async_effect_notification(notification)
        .await
        .map_err(native_error)?;
    if sequence != notification.sequence
        || context_id != notification.context_id
        || frame_id != notification.frame_id
    {
        return Err(BrowserBackendError::Lifecycle {
            operation: "native asynchronous effect dispatch".into(),
            state: "owner-mismatch".into(),
            reason: "the page turn returned effects for a different owner".into(),
        });
    }

    let (browser, window_name) = take_native_browser_effects(engine)?;
    Ok(NativeFrameRuntimeEffects {
        browser,
        frame_scripts,
        events: event_effects,
        window_name,
    })
}

fn take_native_worker_coordinator_effects(
    engine: &mut NativeEngine,
) -> Result<Vec<NativeWorkerCoordinatorEffect>, NativeEngineError> {
    let mut effects = Vec::new();
    let cookie_changes = engine.take_pending_content_cookie_changes()?;
    if !cookie_changes.is_empty() {
        effects.push(NativeWorkerCoordinatorEffect::PageCookieChanges {
            changes: cookie_changes,
        });
    }
    effects.extend(
        engine
            .take_pending_shared_worker_creates()
            .into_iter()
            .map(NativeWorkerCoordinatorEffect::SharedWorkerCreate),
    );
    effects.extend(
        engine
            .take_pending_page_message_port_commands()
            .into_iter()
            .map(NativeWorkerCoordinatorEffect::PageMessagePort),
    );
    Ok(effects)
}

fn append_native_queued_browser_effects(
    target: &mut NativeQueuedBrowserEffects,
    mut source: NativeQueuedBrowserEffects,
) {
    target.0.append(&mut source.0);
    target.1.append(&mut source.1);
    target.2.append(&mut source.2);
    target.3.append(&mut source.3);
    target.4.append(&mut source.4);
    target.5.append(&mut source.5);
    target.6.append(&mut source.6);
}

fn take_native_frame_runtime_effects(
    engine: &mut NativeEngine,
    previous_revision: u64,
) -> Result<NativeFrameRuntimeEffects, BrowserBackendError> {
    let events = engine
        .effects_since(previous_revision)
        .map_err(native_error)?
        .effects;
    let frame_scripts = engine.take_pending_frame_scripts();
    let (browser, window_name) = take_native_browser_effects(engine)?;
    Ok(NativeFrameRuntimeEffects {
        browser,
        frame_scripts,
        events,
        window_name,
    })
}

async fn dispatch_frame_events_to_parent_engine(
    engine: &mut NativeEngine,
    frame_id: &str,
    effects: &[NativeEffect],
) -> Result<
    (
        Vec<NativeFrameScriptRequest>,
        NativeQueuedBrowserEffects,
        Vec<NativeEffect>,
    ),
    BrowserBackendError,
> {
    let previous_revision = engine.revision();
    engine
        .dispatch_frame_events_async(frame_id, effects)
        .await
        .map_err(native_error)?;
    let propagated = engine
        .effects_since(previous_revision)
        .map_err(native_error)?
        .effects;
    let nested = engine.take_pending_frame_scripts();
    let (queued, _) = take_native_browser_effects(engine)?;
    Ok((nested, queued, propagated))
}

async fn dispatch_post_message_to_native_frame(
    engine: &mut NativeEngine,
    message: &NativePostMessageRequest,
    proxy_updates: &[NativeWindowProxyUpdate],
) -> Result<NativeFrameRuntimeEffects, BrowserBackendError> {
    let previous_revision = engine.revision();
    engine
        .sync_window_proxies(proxy_updates)
        .await
        .map_err(native_error)?;
    let target_origin = engine.snapshot().map_err(native_error)?.origin.serialized();
    if !native_message_target_origin_matches(
        &message.source_origin,
        &message.target_origin,
        &target_origin,
    )? {
        return Ok(NativeFrameRuntimeEffects {
            browser: NativeQueuedBrowserEffects::default(),
            frame_scripts: Vec::new(),
            events: Vec::new(),
            window_name: engine.config().window_name.clone(),
        });
    }
    engine
        .dispatch_post_message(
            &message.source_context_id,
            &message.source_origin,
            &message.data,
            &message.transfer_ports,
            &message.object_urls,
        )
        .await
        .map_err(native_error)?;
    take_native_frame_runtime_effects(engine, previous_revision)
}

async fn dispatch_page_message_port_to_native_frame(
    engine: &mut NativeEngine,
    command: &NativePageMessagePortCommand,
) -> Result<NativeFrameRuntimeEffects, BrowserBackendError> {
    let previous_revision = engine.revision();
    if command.close {
        engine
            .dispatch_page_message_port_close(&command.bridge_key)
            .await
            .map_err(native_error)?;
    } else {
        engine
            .dispatch_page_message_port(
                &command.bridge_key,
                &command.data,
                &command.transfer_ports,
                &command.object_urls,
            )
            .await
            .map_err(native_error)?;
    }
    take_native_frame_runtime_effects(engine, previous_revision)
}

async fn dispatch_worker_messages_to_native_frame(
    engine: &mut NativeEngine,
    messages: &[NativeWorkerMessage],
) -> Result<NativeFrameRuntimeEffects, BrowserBackendError> {
    let previous_revision = engine.revision();
    engine
        .dispatch_worker_messages_async(messages)
        .await
        .map_err(native_error)?;
    take_native_frame_runtime_effects(engine, previous_revision)
}

async fn navigate_native_frame(
    engine: &mut NativeEngine,
    navigation: &NativeNavigationRequest,
    proxy_updates: &[NativeWindowProxyUpdate],
    frames: &mut NativeFrameState,
    frame_id: &str,
    sandboxed_modals: bool,
    replacement_sandboxed_modals: bool,
) -> Result<NativeFrameNavigationResult, BrowserBackendError> {
    engine
        .sync_window_proxies(proxy_updates)
        .await
        .map_err(native_error)?;
    let initial_generation = engine.document_generation().map_err(native_error)?;
    let descendant_frame_ids = frames.descendant_ids(frame_id);
    let lifecycle = if engine.navigation_requires_document_lifecycle(&navigation.url) {
        dispatch_native_frame_tree_lifecycle(engine, frames, frame_id, sandboxed_modals, None)
            .await?
    } else {
        NativeFrameLifecycleResult {
            allowed: true,
            cancelled: false,
            navigation: None,
            effects: Vec::new(),
        }
    };
    let mut runtime = NativeFrameRuntimeEffects {
        browser: NativeQueuedBrowserEffects::default(),
        frame_scripts: Vec::new(),
        events: Vec::new(),
        window_name: engine.config().window_name.clone(),
    };
    let mut document_replaced = false;
    if lifecycle.allowed {
        let previous_revision = engine.revision();
        let request = lifecycle
            .navigation
            .clone()
            .unwrap_or_else(|| navigation.clone());
        engine
            .navigate_request_async_after_lifecycle(request, 0, None)
            .await
            .map_err(native_error)?;
        runtime = take_native_frame_runtime_effects(engine, previous_revision)?;
        document_replaced =
            engine.document_generation().map_err(native_error)? != initial_generation;
    }
    Ok(NativeFrameNavigationResult {
        runtime,
        lifecycle,
        document_replaced,
        outgoing_document_generation: initial_generation,
        destroyed_descendant_frame_ids: if document_replaced {
            descendant_frame_ids
        } else {
            Vec::new()
        },
        replacement_sandboxed_modals,
    })
}

async fn native_frame_sandboxed_modals_for_replacement(
    frames: &NativeFrameState,
    active_engine: &NativeEngine,
    frame_id: &str,
) -> Result<bool, BrowserBackendError> {
    let (parent_id, owner_node_index) =
        if frames.active_frame_id == frame_id {
            (
                frames.active_parent_id.as_deref(),
                frames.active_owner_node_index,
            )
        } else {
            let frame = frames.parked.get(frame_id).ok_or_else(|| {
                BrowserBackendError::SelectionFailed {
                    reason: "native frame disappeared while resolving replacement sandbox flags"
                        .into(),
                }
            })?;
            (frame.parent_id.as_deref(), frame.owner_node_index)
        };
    let Some(parent_id) = parent_id else {
        return Ok(false);
    };
    let owner_node_index =
        owner_node_index.ok_or_else(|| BrowserBackendError::SelectionFailed {
            reason: "native child frame is missing its owning iframe node".into(),
        })?;
    let parent_sandboxed_modals = if parent_id == frames.active_frame_id {
        frames.active_sandboxed_modals
    } else {
        frames
            .parked
            .get(parent_id)
            .map(|parent| parent.sandboxed_modals)
            .ok_or_else(|| BrowserBackendError::SelectionFailed {
                reason: "native frame parent disappeared while resolving sandbox flags".into(),
            })?
    };
    let parent_engine = native_frame_engine(frames, active_engine, parent_id)
        .await
        .ok_or_else(|| BrowserBackendError::SelectionFailed {
            reason: "native frame parent has no live document owner".into(),
        })?;
    let sandbox = parent_engine
        .embedded_frame_sources()
        .map_err(native_error)?
        .into_iter()
        .find(|(node_index, _, _)| *node_index == owner_node_index)
        .map(|(_, _, sandbox)| sandbox)
        .ok_or_else(|| BrowserBackendError::SelectionFailed {
            reason: "native child frame owner is no longer present in its parent document".into(),
        })?;
    Ok(iframe_sandboxed_modals(
        parent_sandboxed_modals,
        sandbox.as_deref(),
    ))
}

async fn activate_parked_frame_for_navigation(
    frames: &mut NativeFrameState,
    active_engine: &mut NativeEngine,
    frame_id: &str,
) -> Result<NativeFrameSelectionState, BrowserBackendError> {
    let target =
        frames
            .parked
            .remove(frame_id)
            .ok_or_else(|| BrowserBackendError::SelectionFailed {
                reason: "native ancestor frame disappeared before navigation".into(),
            })?;
    let mut target_engine = lock_native_engine_owner(&target.engine).await;
    let target_generation = target_engine.document_generation().map_err(native_error)?;
    let previous = NativeFrameSelectionState {
        frame_id: frames.active_frame_id.clone(),
        parent_id: frames.active_parent_id.clone(),
        owner_node_index: frames.active_owner_node_index,
        sandboxed_modals: frames.active_sandboxed_modals,
        focused_frame_id: frames.focused_frame_id.clone(),
        discovered_generation: frames.discovered_generation,
    };
    std::mem::swap(active_engine, &mut target_engine);
    frames.parked.insert(
        previous.frame_id.clone(),
        NativeParkedFrame {
            engine: Arc::clone(&target.engine),
            parent_id: previous.parent_id.clone(),
            owner_node_index: previous.owner_node_index,
            sandboxed_modals: previous.sandboxed_modals,
        },
    );
    frames.active_frame_id = frame_id.to_owned();
    frames.active_parent_id = target.parent_id;
    frames.active_owner_node_index = target.owner_node_index;
    frames.active_sandboxed_modals = target.sandboxed_modals;
    frames.focused_frame_id = Some(frame_id.to_owned());
    frames.discovered_generation = Some(target_generation);
    Ok(previous)
}

async fn restore_previous_frame_selection(
    frames: &mut NativeFrameState,
    active_engine: &mut NativeEngine,
    previous: NativeFrameSelectionState,
) -> Result<(), BrowserBackendError> {
    let current_frame_id = frames.active_frame_id.clone();
    let previous_active = frames.parked.remove(&previous.frame_id).ok_or_else(|| {
        BrowserBackendError::SelectionFailed {
            reason: "previously selected native frame disappeared during navigation".into(),
        }
    })?;
    let mut previous_engine = lock_native_engine_owner(&previous_active.engine).await;
    std::mem::swap(active_engine, &mut previous_engine);
    frames.parked.insert(
        current_frame_id,
        NativeParkedFrame {
            engine: Arc::clone(&previous_active.engine),
            parent_id: frames.active_parent_id.clone(),
            owner_node_index: frames.active_owner_node_index,
            sandboxed_modals: frames.active_sandboxed_modals,
        },
    );
    frames.active_frame_id = previous.frame_id;
    frames.active_parent_id = previous.parent_id;
    frames.active_owner_node_index = previous.owner_node_index;
    frames.active_sandboxed_modals = previous.sandboxed_modals;
    frames.focused_frame_id = previous.focused_frame_id;
    frames.discovered_generation = previous.discovered_generation;
    Ok(())
}

fn native_frame_descendants_preorder(frames: &NativeFrameState, root_id: &str) -> Vec<String> {
    fn visit(frames: &NativeFrameState, parent_id: &str, ordered: &mut Vec<String>) {
        let mut children = frames
            .parked
            .iter()
            .filter(|(_, frame)| frame.parent_id.as_deref() == Some(parent_id))
            .map(|(id, frame)| (frame.owner_node_index.unwrap_or(u32::MAX), id.clone()))
            .collect::<Vec<_>>();
        children.sort();
        for (_, child_id) in children {
            ordered.push(child_id.clone());
            visit(frames, &child_id, ordered);
        }
    }

    let mut ordered = Vec::new();
    visit(frames, root_id, &mut ordered);
    ordered
}

fn native_frame_descendants_postorder(frames: &NativeFrameState, root_id: &str) -> Vec<String> {
    fn visit(frames: &NativeFrameState, parent_id: &str, ordered: &mut Vec<String>) {
        let mut children = frames
            .parked
            .iter()
            .filter(|(_, frame)| frame.parent_id.as_deref() == Some(parent_id))
            .map(|(id, frame)| (frame.owner_node_index.unwrap_or(u32::MAX), id.clone()))
            .collect::<Vec<_>>();
        children.sort();
        for (_, child_id) in children {
            visit(frames, &child_id, ordered);
            ordered.push(child_id);
        }
    }

    let mut ordered = Vec::new();
    visit(frames, root_id, &mut ordered);
    ordered
}

async fn dispatch_native_frame_tree_lifecycle(
    root_engine: &mut NativeEngine,
    frames: &mut NativeFrameState,
    root_frame_id: &str,
    root_sandboxed_modals: bool,
    cancellation: Option<&NativeNavigationCancellation>,
) -> Result<NativeFrameLifecycleResult, BrowserBackendError> {
    let descendants = native_frame_descendants_preorder(frames, root_frame_id);
    let mut prompt_shown = false;
    let mut allowed = true;
    let mut navigation = None;
    let mut effects = Vec::with_capacity(descendants.len().saturating_add(1) * 2);

    for frame_id in std::iter::once(root_frame_id.to_owned()).chain(descendants.iter().cloned()) {
        let sandboxed_modals = if frame_id == root_frame_id {
            root_sandboxed_modals
        } else {
            let frame = frames.parked.get(&frame_id).ok_or_else(|| {
                BrowserBackendError::SelectionFailed {
                    reason: "native descendant frame disappeared during beforeunload".into(),
                }
            })?;
            frame.sandboxed_modals
        };
        let previous_revision = if frame_id == root_frame_id {
            root_engine.revision()
        } else {
            let owner = frames
                .parked
                .get(&frame_id)
                .ok_or_else(|| BrowserBackendError::SelectionFailed {
                    reason: "native descendant frame disappeared during beforeunload".into(),
                })?
                .engine
                .clone();
            lock_native_engine_owner(&owner).await.revision()
        };
        let (canceled, sticky_activation, next_navigation) = if frame_id == root_frame_id {
            root_engine
                .dispatch_before_unload_for_navigation()
                .await
                .map_err(native_error)?
        } else {
            let owner = frames
                .parked
                .get(&frame_id)
                .ok_or_else(|| BrowserBackendError::SelectionFailed {
                    reason: "native descendant frame disappeared during beforeunload".into(),
                })?
                .engine
                .clone();
            lock_native_engine_owner(&owner)
                .await
                .dispatch_before_unload_for_navigation()
                .await
                .map_err(native_error)?
        };
        let runtime = if frame_id == root_frame_id {
            take_native_frame_runtime_effects(root_engine, previous_revision)?
        } else {
            let owner = frames
                .parked
                .get(&frame_id)
                .ok_or_else(|| BrowserBackendError::SelectionFailed {
                    reason: "native descendant frame disappeared after beforeunload".into(),
                })?
                .engine
                .clone();
            take_native_frame_runtime_effects(
                &mut *lock_native_engine_owner(&owner).await,
                previous_revision,
            )?
        };
        effects.push(NativeFrameLifecycleEffects {
            frame_id: frame_id.clone(),
            runtime,
        });
        if let Some(next_navigation) = next_navigation {
            if navigation.is_some() {
                return Err(native_error(NativeEngineError::TargetNotActionable {
                    reason: "multiple outgoing lifecycle navigations are not supported".into(),
                }));
            }
            navigation = Some(next_navigation);
        }
        if canceled && sticky_activation && !sandboxed_modals && !prompt_shown {
            prompt_shown = true;
            let confirmation = if frame_id == root_frame_id {
                wait_for_native_frame_beforeunload(root_engine, cancellation).await
            } else {
                let owner = frames
                    .parked
                    .get(&frame_id)
                    .ok_or_else(|| BrowserBackendError::SelectionFailed {
                        reason: "native descendant frame disappeared before its prompt".into(),
                    })?
                    .engine
                    .clone();
                let engine = lock_native_engine_owner(&owner).await;
                wait_for_native_frame_beforeunload(&engine, cancellation).await
            };
            match confirmation {
                Ok(true) => {}
                Ok(false) | Err(NativeEngineError::NavigationCancelled) => allowed = false,
                Err(error) => return Err(native_error(error)),
            }
        }
    }

    let cancelled = cancellation.is_some_and(NativeNavigationCancellation::is_cancelled);
    if cancelled {
        allowed = false;
    }

    if allowed {
        let mut unload_order = native_frame_descendants_postorder(frames, root_frame_id);
        unload_order.push(root_frame_id.to_owned());
        for frame_id in unload_order {
            let previous_revision = if frame_id == root_frame_id {
                root_engine.revision()
            } else {
                let owner = frames
                    .parked
                    .get(&frame_id)
                    .ok_or_else(|| BrowserBackendError::SelectionFailed {
                        reason: "native descendant frame disappeared during unload".into(),
                    })?
                    .engine
                    .clone();
                lock_native_engine_owner(&owner).await.revision()
            };
            let next_navigation = if frame_id == root_frame_id {
                root_engine
                    .dispatch_unload_for_navigation()
                    .await
                    .map_err(native_error)?
            } else {
                let owner = frames
                    .parked
                    .get(&frame_id)
                    .ok_or_else(|| BrowserBackendError::SelectionFailed {
                        reason: "native descendant frame disappeared during unload".into(),
                    })?
                    .engine
                    .clone();
                lock_native_engine_owner(&owner)
                    .await
                    .dispatch_unload_for_navigation()
                    .await
                    .map_err(native_error)?
            };
            let runtime = if frame_id == root_frame_id {
                take_native_frame_runtime_effects(root_engine, previous_revision)?
            } else {
                let owner = frames
                    .parked
                    .get(&frame_id)
                    .ok_or_else(|| BrowserBackendError::SelectionFailed {
                        reason: "native descendant frame disappeared after unload".into(),
                    })?
                    .engine
                    .clone();
                take_native_frame_runtime_effects(
                    &mut *lock_native_engine_owner(&owner).await,
                    previous_revision,
                )?
            };
            effects.push(NativeFrameLifecycleEffects {
                frame_id: frame_id.clone(),
                runtime,
            });
            if let Some(next_navigation) = next_navigation {
                if navigation.is_some() {
                    return Err(native_error(NativeEngineError::TargetNotActionable {
                        reason: "multiple outgoing lifecycle navigations are not supported".into(),
                    }));
                }
                navigation = Some(next_navigation);
            }
        }
    }

    Ok(NativeFrameLifecycleResult {
        allowed,
        cancelled,
        navigation,
        effects,
    })
}

async fn wait_for_native_frame_beforeunload(
    engine: &NativeEngine,
    cancellation: Option<&NativeNavigationCancellation>,
) -> Result<bool, NativeEngineError> {
    if let Some(cancellation) = cancellation {
        tokio::select! {
            result = engine.confirm_beforeunload_for_navigation() => result,
            _ = cancellation.cancelled() => Err(NativeEngineError::NavigationCancelled),
        }
    } else {
        engine.confirm_beforeunload_for_navigation().await
    }
}

fn native_navigation_request_from_parts(
    url: &str,
    method: NativeNavigationMethod,
    body: Option<NativeRequestBody>,
    body_content_type: Option<String>,
    replace_history: bool,
    operation: &str,
) -> Result<NativeNavigationRequest, BrowserBackendError> {
    validate_target_navigation_payload(
        method,
        body.as_ref(),
        body_content_type.as_deref(),
        operation,
    )
    .map_err(native_error)?;
    Ok(NativeNavigationRequest {
        method,
        url: url.to_owned(),
        body,
        body_content_type,
        replace_history,
        target: None,
        object_url: None,
    })
}

fn native_navigation_request_from_popup(
    request: &NativePopupRequest,
) -> Result<NativeNavigationRequest, BrowserBackendError> {
    native_navigation_request_from_parts(
        &request.url,
        request.method,
        request.body.clone(),
        request.body_content_type.clone(),
        false,
        "popup navigation payload",
    )
    .map(|mut navigation| {
        navigation.object_url = request.object_url.clone();
        navigation
    })
}

fn native_navigation_request_from_window(
    request: &NativeWindowNavigationRequest,
) -> Result<NativeNavigationRequest, BrowserBackendError> {
    native_navigation_request_from_parts(
        &request.href,
        request.method,
        request.body.clone(),
        request.body_content_type.clone(),
        request.replace,
        "window navigation payload",
    )
    .map(|mut navigation| {
        navigation.object_url = request.object_url.clone();
        navigation
    })
}

fn project_native_frame(
    engine: &NativeEngine,
    frame_id: &str,
    parent_id: Option<String>,
    active: bool,
) -> Result<FrameInfo, BrowserBackendError> {
    let context = engine.context().map_err(native_error)?;
    Ok(FrameInfo {
        id: frame_id.to_owned(),
        parent_id,
        url: redact_diagnostic_url(&context.url),
        active,
        out_of_process: false,
    })
}

async fn native_frame_script_binding(
    frames: &NativeFrameState,
    active_engine: &NativeEngine,
    frame_id: &str,
    frame: &NativeParkedFrame,
    parent_origin: &NativeOrigin,
) -> Result<NativeFrameScriptBinding, BrowserBackendError> {
    let frame_engine = lock_native_engine_owner(&frame.engine).await;
    Box::pin(native_frame_script_binding_from_engine(
        frames,
        active_engine,
        frame_id,
        &frame_engine,
        frame.owner_node_index,
        parent_origin,
    ))
    .await
}

async fn native_frame_script_binding_from_engine(
    frames: &NativeFrameState,
    active_engine: &NativeEngine,
    frame_id: &str,
    frame_engine: &NativeEngine,
    owner_node_index: Option<u32>,
    parent_origin: &NativeOrigin,
) -> Result<NativeFrameScriptBinding, BrowserBackendError> {
    let child_snapshot = frame_engine.snapshot().map_err(native_error)?;
    let generation = frame_engine.document_generation().map_err(native_error)?;
    let same_origin =
        *parent_origin != NativeOrigin::Opaque && *parent_origin == child_snapshot.origin;
    let children = Box::pin(native_frame_script_children(
        frames,
        active_engine,
        frame_id,
        &child_snapshot.origin,
    ))
    .await?;
    Ok(NativeFrameScriptBinding {
        node_index: owner_node_index.ok_or_else(|| BrowserBackendError::SelectionFailed {
            reason: "native frame owner node disappeared during script projection".into(),
        })?,
        frame_id: frame_id.to_owned(),
        url: child_snapshot.url,
        origin: child_snapshot.origin.serialized(),
        generation,
        revision: child_snapshot.revision,
        same_origin,
        document: frame_engine
            .script_document_snapshot()
            .map_err(native_error)?,
        children,
    })
}

async fn native_frame_script_children(
    frames: &NativeFrameState,
    active_engine: &NativeEngine,
    parent_id: &str,
    parent_origin: &NativeOrigin,
) -> Result<Vec<NativeFrameScriptBinding>, BrowserBackendError> {
    let mut children = Vec::new();
    for (frame_id, frame) in &frames.parked {
        if frame.parent_id.as_deref() == Some(parent_id) {
            children.push(
                native_frame_script_binding(frames, active_engine, frame_id, frame, parent_origin)
                    .await?,
            );
        }
    }
    if frames.active_parent_id.as_deref() == Some(parent_id)
        && !frames.parked.contains_key(&frames.active_frame_id)
    {
        children.push(
            native_frame_script_binding_from_engine(
                frames,
                active_engine,
                &frames.active_frame_id,
                active_engine,
                frames.active_owner_node_index,
                parent_origin,
            )
            .await?,
        );
    }
    children.sort_by_key(|binding| binding.node_index);
    Ok(children)
}

enum NativeEngineReference<'a> {
    Borrowed(&'a NativeEngine),
    Owned(tokio::sync::OwnedMutexGuard<NativeEngine>),
}

impl std::ops::Deref for NativeEngineReference<'_> {
    type Target = NativeEngine;

    fn deref(&self) -> &Self::Target {
        match self {
            Self::Borrowed(engine) => engine,
            Self::Owned(engine) => engine,
        }
    }
}

async fn native_frame_engine<'a>(
    frames: &'a NativeFrameState,
    active_engine: &'a NativeEngine,
    frame_id: &str,
) -> Option<NativeEngineReference<'a>> {
    if frames.active_frame_id == frame_id {
        Some(NativeEngineReference::Borrowed(active_engine))
    } else {
        let owner = frames
            .parked
            .get(frame_id)
            .map(|frame| Arc::clone(&frame.engine))?;
        Some(NativeEngineReference::Owned(owner.lock_owned().await))
    }
}

async fn native_frame_script_window(
    frames: &NativeFrameState,
    active_engine: &NativeEngine,
    frame_id: &str,
    engine: &NativeEngine,
    same_origin: bool,
) -> Result<NativeFrameScriptWindow, BrowserBackendError> {
    let snapshot = engine.snapshot().map_err(native_error)?;
    let generation = engine.document_generation().map_err(native_error)?;
    Ok(NativeFrameScriptWindow {
        context_id: frame_id.to_owned(),
        url: snapshot.url,
        origin: snapshot.origin.serialized(),
        generation,
        revision: snapshot.revision,
        same_origin,
        document: engine.script_document_snapshot().map_err(native_error)?,
        children: native_frame_script_children(frames, active_engine, frame_id, &snapshot.origin)
            .await?,
    })
}

fn native_frame_viewport(
    parent_engine: &NativeEngine,
    owner_node_index: u32,
) -> Result<Option<Viewport>, BrowserBackendError> {
    let layout = parent_engine.layout().map_err(native_error)?;
    let Some(owner) = layout
        .boxes
        .iter()
        .find(|layout_box| layout_box.node_id.index() == owner_node_index)
    else {
        return Ok(None);
    };
    let width = owner
        .content_rect
        .width
        .clamp(1, MAX_NATIVE_VIEWPORT_DIMENSION);
    let height = owner
        .content_rect
        .height
        .clamp(1, MAX_NATIVE_VIEWPORT_DIMENSION);
    Ok(Some(Viewport {
        width,
        height,
        device_scale_factor_milli: parent_engine.config().viewport.device_scale_factor_milli,
    }))
}

fn iframe_sandboxed_modals(inherited: bool, sandbox: Option<&str>) -> bool {
    inherited
        || sandbox.is_some_and(|tokens| {
            !tokens
                .split_ascii_whitespace()
                .any(|token| token.eq_ignore_ascii_case("allow-modals"))
        })
}

async fn reconcile_native_frames(
    frames: &mut NativeFrameState,
    engine: &mut NativeEngine,
) -> Result<(), BrowserBackendError> {
    let generation = engine.document_generation().map_err(native_error)?;
    let revision = engine.document_revision().map_err(native_error)?;
    let active_frame_id = frames.active_frame_id.clone();
    let stamp = NativeFrameDiscoveryStamp {
        document_generation: generation,
        document_revision: revision,
    };
    let previous_stamp = frames.discovered_documents.get(&active_frame_id).copied();
    frames.observed_frame_owner_removal_sequences.retain(
        |(frame_id, document_generation, _), _| {
            frame_id != &active_frame_id || *document_generation == generation
        },
    );
    let mut removed_owner_indices = BTreeSet::new();
    for (owner_node_index, sequence) in engine
        .embedded_frame_owner_removal_sequences()
        .map_err(native_error)?
    {
        let key = (active_frame_id.clone(), generation, owner_node_index);
        let previous_sequence = frames
            .observed_frame_owner_removal_sequences
            .get(&key)
            .copied()
            .unwrap_or_default();
        if sequence > previous_sequence {
            removed_owner_indices.insert(owner_node_index);
            frames
                .observed_frame_owner_removal_sequences
                .insert(key, sequence);
        }
    }
    if previous_stamp == Some(stamp) && removed_owner_indices.is_empty() {
        return Ok(());
    }

    let sources = engine.embedded_frame_sources().map_err(native_error)?;
    let source_owner_indices = sources
        .iter()
        .map(|(node_index, _, _)| *node_index)
        .collect::<BTreeSet<_>>();
    let changed_source_owner_indices = sources
        .iter()
        .filter_map(|(node_index, source, _)| {
            let frame_id = frames.parked.iter().find_map(|(frame_id, frame)| {
                (frame.parent_id.as_deref() == Some(active_frame_id.as_str())
                    && frame.owner_node_index == Some(*node_index))
                .then_some(frame_id)
            })?;
            (frames
                .discovered_frame_sources
                .get(&(frame_id.to_owned(), *node_index))
                != Some(source))
            .then_some(*node_index)
        })
        .collect::<BTreeSet<_>>();
    let generation_changed =
        previous_stamp.is_none_or(|previous| previous.document_generation != generation);
    let mut retired_roots = frames
        .parked
        .iter()
        .filter(|(_, frame)| frame.parent_id.as_deref() == Some(active_frame_id.as_str()))
        .filter_map(|(frame_id, frame)| {
            let owner_node_index = frame.owner_node_index?;
            (generation_changed
                || !source_owner_indices.contains(&owner_node_index)
                || changed_source_owner_indices.contains(&owner_node_index)
                || removed_owner_indices.contains(&owner_node_index))
            .then_some(frame_id.clone())
        })
        .collect::<Vec<_>>();
    retired_roots.sort();
    for frame_id in retired_roots {
        retire_native_frame_subtree(frames, &frame_id);
    }

    let target_id = engine.config().context_id.clone();
    let base_config = engine.config().clone();
    let parent_sandboxed_modals = frames.active_sandboxed_modals;
    let parent_service_worker_clients = engine.service_worker_clients();
    let (embedding_document_url, embedding_frame_sources) = engine.frame_navigation_policy();
    let mut children_to_create = Vec::new();
    for (node_index, source, sandbox) in sources {
        let already_attached = frames.parked.values().any(|frame| {
            frame.parent_id.as_deref() == Some(active_frame_id.as_str())
                && frame.owner_node_index == Some(node_index)
        });
        if !already_attached {
            children_to_create.push((node_index, source, sandbox));
        }
    }
    for (node_index, source, sandbox) in children_to_create {
        if frames.frame_count() >= NATIVE_MAX_FRAMES {
            return Err(BrowserBackendError::SelectionFailed {
                reason: format!("native frame limit reached ({NATIVE_MAX_FRAMES})"),
            });
        }
        let requested_frame_url = engine
            .resolve_embedded_frame_url(&source)
            .map_err(native_error)?;
        let frame_url = if engine
            .allows_embedded_frame_url(&requested_frame_url)
            .map_err(native_error)?
        {
            requested_frame_url
        } else {
            "about:blank".to_owned()
        };
        let frame_viewport = native_frame_viewport(engine, node_index)?;
        let sandboxed_modals = iframe_sandboxed_modals(parent_sandboxed_modals, sandbox.as_deref());
        let child_config = base_config.clone().with_initial_url(frame_url);
        let child_config = if let Some(viewport) = frame_viewport {
            child_config.with_viewport(viewport)
        } else {
            child_config
        };
        let frame_id = frames.next_frame_id(&target_id);
        let mut child = NativeEngine::new_with_browser_shared_workers_and_cookie_jar(
            child_config,
            engine.dialog_control_plane(),
            engine.shared_cookie_jar(),
        )
        .map_err(native_error)?;
        if let Some(notify) = engine.content_process_event_notify() {
            child.set_content_process_event_notify(notify);
        }
        child.set_frame_id(frame_id.clone());
        child.inherit_service_worker_clients(&parent_service_worker_clients);
        let inherited_base_url = engine
            .embedded_frame_inherited_base_url(node_index)
            .map_err(native_error)?;
        if inherited_base_url.is_some() {
            child
                .inherit_srcdoc_resource_policy_from(engine)
                .map_err(native_error)?;
        }
        child.set_embedding_frame_policy(
            embedding_document_url.clone(),
            embedding_frame_sources.clone(),
            inherited_base_url,
        );
        if let Err(error) = child.initialize_async().await {
            let _ = child.close_async().await;
            return Err(native_error(error));
        }
        frames.parked.insert(
            frame_id.clone(),
            NativeParkedFrame {
                engine: Arc::new(tokio::sync::Mutex::new(child)),
                parent_id: Some(active_frame_id.clone()),
                owner_node_index: Some(node_index),
                sandboxed_modals,
            },
        );
        frames
            .discovered_frame_sources
            .insert((frame_id, node_index), source);
    }
    if frames
        .focused_frame_id
        .as_deref()
        .is_some_and(|focused| focused != active_frame_id && !frames.parked.contains_key(focused))
    {
        frames.focused_frame_id = Some(active_frame_id.clone());
    }
    frames.discovered_generation = Some(generation);
    frames.discovered_documents.insert(active_frame_id, stamp);
    Ok(())
}

fn retire_native_frame_subtree(frames: &mut NativeFrameState, root_frame_id: &str) {
    let mut frame_ids = frames.descendant_ids(root_frame_id);
    frame_ids.push(root_frame_id.to_owned());
    for frame_id in frame_ids {
        if let Some(frame) = frames.parked.remove(&frame_id) {
            if let (Some(parent_id), Some(owner_node_index)) =
                (frame.parent_id.as_deref(), frame.owner_node_index)
            {
                frames
                    .discovered_frame_sources
                    .remove(&(parent_id.to_owned(), owner_node_index));
            }
            frames.pending_retired.push(NativeRetiredFrame {
                frame_id: frame_id.clone(),
                engine: frame.engine,
            });
        }
        frames.discovered_documents.remove(&frame_id);
        frames
            .observed_frame_owner_removal_sequences
            .retain(|(observed_frame_id, _, _), _| observed_frame_id != &frame_id);
        if frames.focused_frame_id.as_deref() == Some(frame_id.as_str()) {
            frames.focused_frame_id = Some(frames.active_frame_id.clone());
        }
    }
}

async fn reconcile_native_frame_tree(
    frames: &mut NativeFrameState,
    active_engine: &mut NativeEngine,
) -> Result<(), BrowserBackendError> {
    let target_id = active_engine.config().context_id.clone();
    let root_frame_id = native_main_frame_id(&target_id);
    let original_active_frame_id = frames.active_frame_id.clone();
    let original_focused_frame_id = frames.focused_frame_id.clone();
    if root_frame_id != frames.active_frame_id && !frames.parked.contains_key(&root_frame_id) {
        return Err(BrowserBackendError::SelectionFailed {
            reason: "native frame tree has no live root document".into(),
        });
    }

    let mut pending_parents = VecDeque::from([root_frame_id]);
    let mut visited = BTreeSet::new();
    while let Some(parent_frame_id) = pending_parents.pop_front() {
        if !visited.insert(parent_frame_id.clone()) {
            continue;
        }
        if parent_frame_id != frames.active_frame_id {
            if !frames.parked.contains_key(&parent_frame_id) {
                continue;
            }
            activate_parked_frame_for_navigation(frames, active_engine, &parent_frame_id).await?;
        }
        reconcile_native_frames(frames, active_engine).await?;
        let mut children = frames
            .parked
            .iter()
            .filter(|(_, frame)| frame.parent_id.as_deref() == Some(parent_frame_id.as_str()))
            .map(|(frame_id, frame)| (frame.owner_node_index.unwrap_or(u32::MAX), frame_id.clone()))
            .collect::<Vec<_>>();
        children.sort();
        pending_parents.extend(children.into_iter().map(|(_, frame_id)| frame_id));
    }

    if frames.active_frame_id != original_active_frame_id
        && frames.parked.contains_key(&original_active_frame_id)
    {
        activate_parked_frame_for_navigation(frames, active_engine, &original_active_frame_id)
            .await?;
    }
    frames.focused_frame_id = match original_focused_frame_id {
        Some(focused)
            if focused == frames.active_frame_id || frames.parked.contains_key(&focused) =>
        {
            Some(focused)
        }
        Some(_) => Some(frames.active_frame_id.clone()),
        None => None,
    };
    Ok(())
}

fn order_native_frames(frames: Vec<FrameInfo>) -> Vec<FrameInfo> {
    fn visit(id: &str, remaining: &mut BTreeMap<String, FrameInfo>, ordered: &mut Vec<FrameInfo>) {
        let Some(frame) = remaining.remove(id) else {
            return;
        };
        let child_ids = remaining
            .iter()
            .filter(|(_, child)| child.parent_id.as_deref() == Some(id))
            .map(|(child_id, _)| child_id.clone())
            .collect::<Vec<_>>();
        ordered.push(frame);
        for child_id in child_ids {
            visit(&child_id, remaining, ordered);
        }
    }

    let mut remaining = frames
        .into_iter()
        .map(|frame| (frame.id.clone(), frame))
        .collect::<BTreeMap<_, _>>();
    let root_ids = remaining
        .iter()
        .filter(|(_, frame)| frame.parent_id.is_none())
        .map(|(id, _)| id.clone())
        .collect::<Vec<_>>();
    let mut ordered = Vec::new();
    for root_id in root_ids {
        visit(&root_id, &mut remaining, &mut ordered);
    }
    let remaining_ids = remaining.keys().cloned().collect::<Vec<_>>();
    for frame_id in remaining_ids {
        visit(&frame_id, &mut remaining, &mut ordered);
    }
    ordered
}

async fn close_parked_frames(frames: &mut NativeFrameState) -> Result<(), BrowserBackendError> {
    let parked = std::mem::take(&mut frames.parked);
    let mut first_error = None;
    for (_, frame) in parked {
        let mut engine = lock_native_engine_owner(&frame.engine).await;
        if engine.lifecycle() != super::native_engine::NativeLifecycleState::Running {
            continue;
        }
        if let Err(error) = engine.close_async().await.map_err(native_error)
            && first_error.is_none()
        {
            first_error = Some(error);
        }
    }
    first_error.map_or(Ok(()), Err)
}

fn poisoned_lock_error(operation: BackendOperation, owner: &str) -> BrowserBackendError {
    BrowserBackendError::Lifecycle {
        operation: operation_name(operation).into(),
        state: "poisoned".into(),
        reason: format!("native {owner} lock is unavailable"),
    }
}

fn try_lock_native_engine_owner(
    owner: &NativeEngineOwner,
    operation: BackendOperation,
    owner_name: &str,
) -> Result<tokio::sync::OwnedMutexGuard<NativeEngine>, BrowserBackendError> {
    owner
        .clone()
        .try_lock_owned()
        .map_err(|_| BrowserBackendError::Lifecycle {
            operation: operation_name(operation).into(),
            state: "busy".into(),
            reason: format!(
                "{owner_name} is processing asynchronous work; retry the synchronous operation"
            ),
        })
}

async fn lock_native_engine_owner(
    owner: &NativeEngineOwner,
) -> tokio::sync::OwnedMutexGuard<NativeEngine> {
    Arc::clone(owner).lock_owned().await
}

#[cfg(test)]
async fn lock_native_engine_owner_for_cookie_delivery_test(
    owner: &NativeEngineOwner,
    hook: &NativeCookieChangesDeliveryTestHook,
) -> tokio::sync::OwnedMutexGuard<NativeEngine> {
    let mut lock = Box::pin(Arc::clone(owner).lock_owned());
    let mut pending_notified = false;
    std::future::poll_fn(|context| {
        let result = lock.as_mut().poll(context);
        if result.is_pending() && !pending_notified {
            hook.owner_lock_pending.notify_one();
            pending_notified = true;
        }
        result
    })
    .await
}

fn require_context_id(
    context_id: &str,
    active_context_id: &str,
) -> Result<(), BrowserBackendError> {
    if context_id == active_context_id {
        return Ok(());
    }
    Err(BrowserBackendError::InvalidConfiguration {
        field: "context id".into(),
        reason: "native engine accepts only its active context".into(),
    })
}

fn validate_native_topology_id(id: &str) -> Result<(), BrowserBackendError> {
    crate::browser::session::validate_topology_id(id).map_err(|error| {
        BrowserBackendError::SelectionFailed {
            reason: error.to_string(),
        }
    })
}

fn native_main_frame_id(context_id: &str) -> String {
    format!("{context_id}:main")
}

fn native_error(error: NativeEngineError) -> BrowserBackendError {
    bound_native_error_text(native_error_unbounded(error))
}

fn bound_native_error_text(error: BrowserBackendError) -> BrowserBackendError {
    use crate::browser::session::truncate_utf8_bytes;
    use crate::browser_backend::{MAX_DIAGNOSTIC_BYTES, MAX_LIMITATION_BYTES};
    let id = |value: String| truncate_utf8_bytes(&value, MAX_BACKEND_ID_BYTES);
    let reason = |value: String| truncate_utf8_bytes(&value, MAX_DIAGNOSTIC_BYTES);
    match error {
        BrowserBackendError::InvalidConfiguration {
            field,
            reason: text,
        } => BrowserBackendError::InvalidConfiguration {
            field: id(field),
            reason: reason(text),
        },
        BrowserBackendError::Connection {
            operation,
            reason: text,
        } => BrowserBackendError::Connection {
            operation: id(operation),
            reason: reason(text),
        },
        BrowserBackendError::UnsupportedOperation {
            operation,
            reason: text,
        } => BrowserBackendError::UnsupportedOperation {
            operation: id(operation),
            reason: reason(text),
        },
        BrowserBackendError::Lifecycle {
            operation,
            state,
            reason: text,
        } => BrowserBackendError::Lifecycle {
            operation: id(operation),
            state: truncate_utf8_bytes(&state, MAX_LIMITATION_BYTES),
            reason: reason(text),
        },
        BrowserBackendError::SelectionFailed { reason: text } => {
            BrowserBackendError::SelectionFailed {
                reason: reason(text),
            }
        }
        other => other,
    }
}

fn native_error_unbounded(error: NativeEngineError) -> BrowserBackendError {
    match error {
        NativeEngineError::InvalidConfiguration { field, reason } => {
            BrowserBackendError::InvalidConfiguration { field, reason }
        }
        NativeEngineError::Lifecycle {
            operation,
            state,
            reason,
        } => BrowserBackendError::Lifecycle {
            operation,
            state: state.as_str().into(),
            reason,
        },
        NativeEngineError::UnsupportedUrl { reason } => BrowserBackendError::InvalidConfiguration {
            field: "navigation URL".into(),
            reason,
        },
        NativeEngineError::Network { operation, reason } => {
            BrowserBackendError::Connection { operation, reason }
        }
        NativeEngineError::Worker { operation, reason } => {
            BrowserBackendError::Connection { operation, reason }
        }
        NativeEngineError::WorkerFailure {
            operation,
            kind,
            reason,
        } => BrowserBackendError::Connection {
            operation,
            reason: format!("{kind:?}: {reason}"),
        },
        NativeEngineError::NavigationCancelled => BrowserBackendError::Lifecycle {
            operation: "navigate".into(),
            state: "cancelled".into(),
            reason: "navigation was stopped before its document committed".into(),
        },
        NativeEngineError::StorageProfileLocked { path } => BrowserBackendError::Connection {
            operation: "storage".into(),
            reason: format!("native Web Storage profile is already owned: {path}"),
        },
        NativeEngineError::Parse { offset, reason } => BrowserBackendError::InvalidConfiguration {
            field: "native HTML document".into(),
            reason: format!("parse failure at byte {offset}: {reason}"),
        },
        NativeEngineError::LimitExceeded {
            resource,
            limit,
            actual,
        } => BrowserBackendError::InvalidConfiguration {
            field: resource,
            reason: format!("value {actual} exceeds limit {limit}"),
        },
        NativeEngineError::Scheduler { reason } => BrowserBackendError::InvalidConfiguration {
            field: "native scheduler".into(),
            reason,
        },
        NativeEngineError::TargetNotFound => BrowserBackendError::UnsupportedOperation {
            operation: "action".into(),
            reason: "native action target was not found".into(),
        },
        NativeEngineError::AmbiguousTarget { matches } => {
            BrowserBackendError::UnsupportedOperation {
                operation: "action".into(),
                reason: format!(
                    "native action target matched {matches} elements; exactly one is required"
                ),
            }
        }
        NativeEngineError::DetachedTarget => BrowserBackendError::UnsupportedOperation {
            operation: "action".into(),
            reason: "native action target is stale or detached; observe again".into(),
        },
        NativeEngineError::TargetNotActionable { reason } => {
            BrowserBackendError::UnsupportedOperation {
                operation: "action".into(),
                reason: format!("native action target is not actionable: {reason}"),
            }
        }
        NativeEngineError::DisabledTarget => BrowserBackendError::UnsupportedOperation {
            operation: "action".into(),
            reason: "native action target is disabled".into(),
        },
        NativeEngineError::ReadOnlyTarget => BrowserBackendError::UnsupportedOperation {
            operation: "action".into(),
            reason: "native action target is read-only".into(),
        },
    }
}

fn operation_name(operation: BackendOperation) -> &'static str {
    match operation {
        BackendOperation::Initialize => "initialize",
        BackendOperation::Close => "close",
        BackendOperation::Navigate => "navigate",
        BackendOperation::Contexts => "contexts",
        BackendOperation::Evidence => "evidence",
        BackendOperation::Action => "action",
        BackendOperation::Effects => "effects",
        BackendOperation::Script => "script",
        BackendOperation::Capture => "capture",
        BackendOperation::Storage => "storage",
        BackendOperation::Prompt => "prompt",
        BackendOperation::Download => "download",
    }
}

async fn run_native_async_effect_pump_operation<F, T>(
    stop_notify: &tokio::sync::Notify,
    operation: F,
) -> Option<T>
where
    F: Future<Output = T>,
{
    tokio::select! {
        biased;
        _ = stop_notify.notified() => None,
        result = operation => Some(result),
    }
}

#[cfg(test)]
mod tests {
    use super::{
        BackendOperation, BrowserCapability, NativeBrowserEffectReadiness,
        NativeBrowserEffectSource, NativeContentAsyncEffectNotification, NativeCookieChange,
        NativeCookieChangesDeliveryTestHook, NativeEngineBackend, NativeFrameRoute,
        NativeFrameState, NativePageMessagePortCommand, NativePageMessagePortDeliveryTestHook,
        NativePageMessagePortRoute, NativeParkedFrame, NativeServiceWorkerPublicationTestHook,
        NativeSharedWorkerCreateRequest, NativeSharedWorkerPageRoute,
        activate_parked_frame_for_navigation, dispatch_native_frame_tree_lifecycle,
        iframe_sandboxed_modals, lock_native_engine_owner, next_ready_native_browser_effect_source,
    };
    use crate::browser::native_engine::{
        NativeCookieProfileEntry, NativeDialogControlPlane, NativeEngine, NativeEngineConfig,
        NativeMessagePortTransfer, NativeNodeSubtreeTransfer, NativeOrigin,
    };
    use std::sync::Arc;

    #[test]
    fn native_errors_bound_long_diagnostics_to_backend_limits() {
        use crate::browser_backend::BackendContract as _;
        let error = super::native_error(crate::browser::native_engine::NativeEngineError::Worker {
            operation: "o".repeat(crate::browser_backend::MAX_BACKEND_ID_BYTES + 10),
            reason: "é".repeat(crate::browser_backend::MAX_DIAGNOSTIC_BYTES),
        });
        let crate::browser_backend::BrowserBackendError::Connection { operation, reason } = &error
        else {
            panic!("worker errors must map to connection errors: {error:?}");
        };
        assert_eq!(
            operation.len(),
            crate::browser_backend::MAX_BACKEND_ID_BYTES
        );
        assert!(reason.len() <= crate::browser_backend::MAX_DIAGNOSTIC_BYTES);
        assert!(reason.starts_with('é'));
        error
            .validate()
            .expect("bounded native errors must satisfy backend error validation");
    }

    #[tokio::test]
    async fn page_metadata_reports_pending_when_native_state_is_busy() {
        let backend = NativeEngineBackend::new(NativeEngineConfig::default())
            .expect("native backend must construct");
        let owner = {
            let engine = backend
                .engine
                .lock()
                .expect("engine owner lock must be available");
            Arc::clone(&engine)
        };
        let _engine = Arc::clone(&owner).lock_owned().await;
        assert!(
            backend
                .try_page_metadata()
                .expect("busy metadata read must not be an error")
                .is_none()
        );

        drop(_engine);
        let _targets = backend
            .targets
            .lock()
            .expect("target lock must be available");
        assert!(
            backend
                .try_page_metadata()
                .expect("busy target read must not be an error")
                .is_none()
        );
        drop(_targets);
        let _pump = backend
            .async_effect_pump_error
            .lock()
            .expect("pump error lock must be available");
        assert!(
            backend
                .try_page_metadata()
                .expect("busy pump error read must not be an error")
                .is_none()
        );
    }

    #[test]
    fn native_backend_profile_describes_bounded_navigation_and_script_support() {
        let profile = NativeEngineBackend::profile_for("0.3.14")
            .expect("native capability profile must be valid");
        let navigation = profile
            .capabilities
            .get(&BrowserCapability::Navigation)
            .expect("navigation capability must be present")
            .limitations
            .join("; ");
        assert!(navigation.contains("selected parent-brokered stylesheet/CSS import/font"));
        assert!(navigation.contains("image/media"));
        assert!(navigation.contains("bounded parent-brokered HTML image preloads"));
        assert!(navigation.contains("fetch-priority scheduling remain open"));
        assert!(navigation.contains("full browser-wide page-loading parity"));
        assert!(navigation.contains("remain open"));
        assert!(!navigation.contains("broad subresources remain open"));

        let script = profile
            .capabilities
            .get(&BrowserCapability::Script)
            .expect("script capability must be present")
            .limitations
            .join("; ");
        for bounded_surface in [
            "Dedicated/Shared/ServiceWorker API slices",
            "parent-owned Fetch/CORS and XHR cover text/binary bodies, FormData/File/Blob/URLSearchParams, and bounded streams",
            "bounded WebSocket/EventSource transports",
            "selected script/style/image/media resource loads",
        ] {
            assert!(
                script.contains(bounded_surface),
                "missing {bounded_surface}"
            );
        }
        assert!(script.contains("Full Web IDL identity"));
        assert!(script.contains("task-source/scheduler parity"));
        assert!(!script.contains("binary/stream parity, workers, subresources"));
    }

    async fn initialized_fixture_backend(
        url: &str,
        additional_fixture_urls: &[&str],
    ) -> NativeEngineBackend {
        let mut config = NativeEngineConfig::default()
            .with_initial_url(url)
            .with_fixture(url, "<main>async effect owner</main>")
            .expect("async effect fixture must validate");
        for fixture_url in additional_fixture_urls {
            config = config
                .with_fixture(*fixture_url, "<main>async effect owner</main>")
                .expect("additional async effect fixture must validate");
        }
        let backend = NativeEngineBackend::new(config).expect("native backend must construct");
        let owner = backend
            .engine
            .lock()
            .expect("active engine lock must be available")
            .clone();
        owner
            .lock_owned()
            .await
            .initialize_async()
            .await
            .expect("fixture owner must initialize");
        backend
    }

    fn shared_worker_request(
        context_id: String,
        frame_id: String,
        document_generation: u32,
        bridge_key: &str,
    ) -> NativeSharedWorkerCreateRequest {
        NativeSharedWorkerCreateRequest {
            page_worker_id: 1,
            source_context_id: context_id,
            source_frame_id: frame_id,
            document_generation,
            constructor_origin: NativeOrigin::Opaque,
            owner_url: "fixture://shared-worker-route.test/page".into(),
            href: "fixture://shared-worker-route.test/worker.js".into(),
            name: "route-test".into(),
            worker_type: "module".into(),
            credentials: "include".into(),
            extended_lifetime: false,
            referrer_policy: None,
            transfer_port: NativeMessagePortTransfer {
                bridge_key: bridge_key.into(),
                port_id: 1,
                peer_id: 2,
                hidden: false,
            },
        }
    }

    #[tokio::test]
    async fn shared_worker_registration_preflight_failures_leave_no_routes() {
        let backend =
            initialized_fixture_backend("fixture://shared-worker-route.test/page", &[]).await;
        let owner = backend
            .engine
            .lock()
            .expect("active owner slot must be available")
            .clone();
        let source_engine = owner.lock_owned().await;
        let context_id = source_engine.config().context_id.clone();
        let frame_id = backend
            .active_frame_id()
            .expect("fixture main frame must be available");
        let generation = source_engine
            .document_generation()
            .expect("fixture document generation must be available");

        backend
            .shared_workers
            .lock()
            .expect("SharedWorker coordinator must be available")
            .next_connection_id = u64::from(u32::MAX) + 1;
        let exhausted_request = shared_worker_request(
            context_id.clone(),
            frame_id.clone(),
            generation,
            "exhausted",
        );
        assert!(matches!(
            backend.register_shared_worker_connection_with_owner_locked(
                &source_engine,
                &exhausted_request
            ),
            Err(crate::browser_backend::BrowserBackendError::SelectionFailed { .. })
        ));
        assert!(
            backend
                .page_message_port_routes
                .lock()
                .expect("page route map must be available")
                .is_empty()
        );
        assert!(
            backend
                .shared_workers
                .lock()
                .expect("SharedWorker coordinator must be available")
                .page_ports
                .is_empty()
        );

        backend
            .shared_workers
            .lock()
            .expect("SharedWorker coordinator must be available")
            .next_connection_id = 1;
        let stale_request = shared_worker_request(
            context_id,
            frame_id,
            generation.checked_add(1).expect("test generation must fit"),
            "stale-generation",
        );
        assert!(matches!(
            backend.register_shared_worker_connection_with_owner_locked(
                &source_engine,
                &stale_request
            ),
            Err(crate::browser_backend::BrowserBackendError::SelectionFailed { .. })
        ));
        assert!(
            backend
                .page_message_port_routes
                .lock()
                .expect("page route map must be available")
                .is_empty()
        );
        assert!(
            backend
                .shared_workers
                .lock()
                .expect("SharedWorker coordinator must be available")
                .page_ports
                .is_empty()
        );

        drop(source_engine);
        backend
            .close_all()
            .await
            .expect("fixture backend must close cleanly");
    }

    #[tokio::test]
    async fn shared_worker_message_route_waits_for_busy_owner_without_holding_targets() {
        let backend =
            initialized_fixture_backend("fixture://message-port-route.test/page", &[]).await;
        let owner = backend
            .engine
            .lock()
            .expect("active owner slot must be available")
            .clone();
        let initial_owner = owner.clone().lock_owned().await;
        let context_id = initial_owner.config().context_id.clone();
        let document_generation = initial_owner
            .document_generation()
            .expect("fixture owner must expose its document generation");
        drop(initial_owner);
        let frame_id = backend
            .active_frame_id()
            .expect("fixture main frame must be available");
        backend
            .page_message_port_routes
            .lock()
            .expect("page route map must be available")
            .insert(
                "worker-response".into(),
                NativePageMessagePortRoute {
                    context_id: context_id.clone(),
                    frame_id: frame_id.clone(),
                },
            );

        let owner_guard = owner.lock_owned().await;
        let route_backend = NativeEngineBackend {
            inner: Arc::clone(&backend.inner),
            pump_handle: true,
        };
        let identity_backend = NativeEngineBackend {
            inner: Arc::clone(&backend.inner),
            pump_handle: true,
        };
        let identity_frame_id = frame_id.clone();
        let mut identity_lookup = tokio::spawn(async move {
            identity_backend
                .frame_owner_identity(&identity_frame_id)
                .await
        });
        let mut lookup = tokio::spawn(async move {
            route_backend
                .page_message_port_route("worker-response")
                .await
        });
        tokio::task::yield_now().await;
        assert!(
            !identity_lookup.is_finished(),
            "asynchronous owner identity lookup must wait for a busy frame owner"
        );
        assert!(
            !lookup.is_finished(),
            "route delivery must await, not fail on, the temporarily busy owner"
        );
        assert!(
            backend.targets.try_lock().is_ok(),
            "route delivery must release the target registry before awaiting the owner"
        );

        drop(owner_guard);
        let identity =
            tokio::time::timeout(std::time::Duration::from_secs(1), &mut identity_lookup)
                .await
                .expect("owner identity lookup must resume when the owner becomes available")
                .expect("owner identity lookup task must complete")
                .expect("owner identity lookup must not return a transient busy error")
                .expect("live frame must retain an owner");
        assert_eq!(identity, (context_id.clone(), document_generation));
        let route = tokio::time::timeout(std::time::Duration::from_secs(1), &mut lookup)
            .await
            .expect("route lookup must resume when the owner becomes available")
            .expect("route lookup task must complete")
            .expect("route lookup must not return a transient busy error")
            .expect("live MessagePort route must remain registered");
        assert_eq!(route.context_id, context_id);
        backend
            .close_all()
            .await
            .expect("fixture backend must close cleanly");
    }

    #[tokio::test]
    async fn cookie_change_delivery_waits_without_holding_target_registry() {
        let url = "fixture://cookie-delivery-lock.test/root";
        let backend = initialized_fixture_backend(url, &[]).await;
        let active_owner = backend
            .engine
            .lock()
            .expect("active engine owner must be available")
            .clone();
        let owner_guard = active_owner.clone().lock_owned().await;
        let hook = Arc::new(NativeCookieChangesDeliveryTestHook {
            owner_lock_pending: tokio::sync::Notify::new(),
        });
        *backend
            .cookie_changes_delivery_hook
            .lock()
            .expect("cookie delivery test hook must be available") = Some(Arc::clone(&hook));

        let owner_waiting = hook.owner_lock_pending.notified();
        let mut delivery = Box::pin(backend.deliver_cookie_changes(
            vec![NativeCookieChange {
                name: "lock-test".into(),
                domain: "cookie-delivery-lock.test".into(),
                path: "/".into(),
                cookie: Some(NativeCookieProfileEntry {
                    name: "lock-test".into(),
                    value: "applied".into(),
                    domain: "cookie-delivery-lock.test".into(),
                    path: "/".into(),
                    host_only: true,
                    secure: false,
                    http_only: false,
                    same_site: Some("Lax".into()),
                    priority: None,
                    expires_at_unix_seconds: None,
                }),
            }],
            false,
            "test native cookie delivery",
        ));
        tokio::select! {
            _ = owner_waiting => {}
            _ = &mut delivery => panic!("cookie delivery must wait for the locked active owner"),
        }

        assert!(
            backend.targets.try_lock().is_ok(),
            "cookie delivery must release the target registry before awaiting its owner"
        );

        drop(owner_guard);
        tokio::time::timeout(std::time::Duration::from_secs(2), &mut delivery)
            .await
            .expect("cookie delivery must resume after owner release")
            .expect("cookie changes must apply successfully");
        *backend
            .cookie_changes_delivery_hook
            .lock()
            .expect("cookie delivery test hook must be available") = None;
        backend
            .close_all()
            .await
            .expect("fixture backend must close cleanly");
    }

    #[tokio::test]
    async fn parked_frame_message_port_close_waits_without_holding_target_registry() {
        let root_url = "fixture://parked-message-port-lock.test/root";
        let target_url = "fixture://parked-message-port-lock.test/target";
        let frame_url = "fixture://parked-message-port-lock.test/frame";
        let backend = initialized_fixture_backend(root_url, &[target_url, frame_url]).await;
        let target = backend
            .create_target(target_url)
            .await
            .expect("parked fixture target must initialize");
        let target_owner = {
            let targets = backend
                .lock_targets(BackendOperation::Script)
                .expect("target registry must be available");
            Arc::clone(
                &targets
                    .parked
                    .get(&target.id)
                    .expect("created target must remain parked")
                    .engine,
            )
        };
        let target_config = lock_native_engine_owner(&target_owner)
            .await
            .config()
            .clone();
        let frame_id = format!("{}:frame-message-port", target.id);
        let frame_engine = lifecycle_test_engine(target_config, frame_url, &frame_id).await;
        let frame_owner = Arc::new(tokio::sync::Mutex::new(frame_engine));
        let bridge_key = "parked-message-port-close".to_owned();
        {
            let mut targets = backend
                .lock_targets(BackendOperation::Script)
                .expect("target registry must be available");
            let target_state = targets
                .parked
                .get_mut(&target.id)
                .expect("created target must remain parked");
            let parent_id = target_state.frames.active_frame_id.clone();
            target_state.frames.parked.insert(
                frame_id.clone(),
                NativeParkedFrame {
                    engine: Arc::clone(&frame_owner),
                    parent_id: Some(parent_id),
                    owner_node_index: None,
                    sandboxed_modals: false,
                },
            );
        }
        backend
            .page_message_port_routes
            .lock()
            .expect("page route map must be available")
            .insert(
                bridge_key.clone(),
                NativePageMessagePortRoute {
                    context_id: target.id.clone(),
                    frame_id: frame_id.clone(),
                },
            );
        backend
            .shared_workers
            .lock()
            .expect("SharedWorker coordinator must be available")
            .page_ports
            .insert(
                bridge_key.clone(),
                NativeSharedWorkerPageRoute {
                    context_id: target.id.clone(),
                    frame_id: frame_id.clone(),
                    document_generation: 1,
                },
            );

        let hook = Arc::new(NativePageMessagePortDeliveryTestHook {
            route_resolved: tokio::sync::Notify::new(),
            resume: tokio::sync::Notify::new(),
        });
        *backend
            .page_message_port_delivery_hook
            .lock()
            .expect("delivery test hook must be available") = Some(Arc::clone(&hook));
        let route_resolved = hook.route_resolved.notified();
        let command = NativePageMessagePortCommand {
            bridge_key: bridge_key.clone(),
            data: serde_json::Value::Null,
            close: true,
            transfer_ports: Vec::new(),
            object_urls: Vec::new(),
            source_context_id: target.id.clone(),
            source_frame_id: frame_id,
        };
        let mut delivery = Box::pin(backend.deliver_page_message_port(command));
        tokio::select! {
            _ = route_resolved => {}
            _ = &mut delivery => panic!("delivery must stop at the route-resolution test barrier"),
        }

        let frame_guard = frame_owner.clone().lock_owned().await;
        hook.resume.notify_one();
        assert!(
            tokio::time::timeout(std::time::Duration::from_millis(35), &mut delivery)
                .await
                .is_err(),
            "delivery must remain pending while the parked-frame owner is busy"
        );
        assert!(
            backend.targets.try_lock().is_ok(),
            "parked-frame delivery must release the target registry before awaiting its owner"
        );

        drop(frame_guard);
        tokio::time::timeout(std::time::Duration::from_secs(2), &mut delivery)
            .await
            .expect("parked-frame delivery must resume after owner release")
            .expect("MessagePort close must dispatch successfully");
        assert!(
            !backend
                .page_message_port_routes
                .lock()
                .expect("page route map must be available")
                .contains_key(&bridge_key),
            "close delivery must remove its page route"
        );
        assert!(
            !backend
                .shared_workers
                .lock()
                .expect("SharedWorker coordinator must be available")
                .page_ports
                .contains_key(&bridge_key),
            "close delivery must remove its coordinator route"
        );
        backend
            .close_all()
            .await
            .expect("fixture backend must close cleanly");
    }

    #[tokio::test]
    async fn asynchronous_effect_pump_dispatches_to_parked_target_owner() {
        let backend = initialized_fixture_backend(
            "fixture://async-pump.test/root",
            &["fixture://async-pump.test/parked"],
        )
        .await;
        let target = backend
            .create_target("fixture://async-pump.test/parked")
            .await
            .expect("parked fixture target must initialize");
        let notification = NativeContentAsyncEffectNotification {
            sequence: 3,
            context_id: target.id.clone(),
            frame_id: format!("{}:main", target.id),
        };
        backend
            .pending_async_effect_notifications
            .lock()
            .expect("async effect queue lock must be available")
            .push_back(notification);

        backend
            .pump_pending_async_effect_notifications()
            .await
            .expect("matching parked owner notification must dispatch");

        assert!(
            backend
                .pending_async_effect_notifications
                .lock()
                .expect("async effect queue lock must be available")
                .is_empty()
        );
        assert!(
            backend
                .lock_targets(BackendOperation::Contexts)
                .expect("target registry lock must be available")
                .parked
                .contains_key(&target.id)
        );
        backend
            .close_all()
            .await
            .expect("all fixture owners must close");
    }

    #[tokio::test]
    async fn asynchronous_effect_pump_rejects_frame_routed_to_wrong_context() {
        let backend =
            initialized_fixture_backend("fixture://async-pump-owner.test/root", &[]).await;
        let owner_id = backend
            .lock_engine_raw(BackendOperation::Effects)
            .await
            .expect("active engine lock must be available")
            .config()
            .context_id
            .clone();
        let frame_id = backend
            .active_frame_id()
            .expect("active frame must be available");
        backend
            .pending_async_effect_notifications
            .lock()
            .expect("async effect queue lock must be available")
            .push_back(NativeContentAsyncEffectNotification {
                sequence: 4,
                context_id: "different-context".into(),
                frame_id,
            });

        let error = backend
            .pump_pending_async_effect_notifications()
            .await
            .expect_err("a frame must not be redirected to a different context");
        assert!(matches!(
            error,
            crate::browser_backend::BrowserBackendError::SelectionFailed { .. }
        ));
        assert_eq!(
            backend
                .pending_async_effect_notifications
                .lock()
                .expect("async effect queue lock must be available")
                .len(),
            1
        );
        assert_eq!(
            backend
                .lock_engine_raw(BackendOperation::Effects)
                .await
                .expect("active engine lock must be available")
                .config()
                .context_id,
            owner_id
        );
        backend.close_all().await.expect("fixture owner must close");
    }

    #[tokio::test]
    async fn async_effect_owner_wait_does_not_hold_target_registry() {
        let backend = initialized_fixture_backend("fixture://async-pump-lock.test/root", &[]).await;
        let active_owner = backend
            .engine
            .lock()
            .expect("active engine owner slot must be available")
            .clone();
        let active_guard = active_owner.lock_owned().await;
        let pump_backend = NativeEngineBackend {
            inner: std::sync::Arc::clone(&backend.inner),
            pump_handle: true,
        };
        let mut pump_task =
            tokio::spawn(async move { pump_backend.take_live_async_effect_notifications().await });

        assert!(
            tokio::time::timeout(std::time::Duration::from_millis(20), &mut pump_task)
                .await
                .is_err(),
            "notification draining must wait for the locked active owner"
        );
        assert!(
            backend.inner.targets.try_lock().is_ok(),
            "notification draining must release the target registry before awaiting an owner"
        );

        drop(active_guard);
        tokio::time::timeout(std::time::Duration::from_secs(1), &mut pump_task)
            .await
            .expect("notification draining must resume after the owner is released")
            .expect("notification draining task must complete")
            .expect("fixture owner notifications must be readable");
        backend.close_all().await.expect("fixture owner must close");
    }

    #[tokio::test]
    async fn parent_frame_event_wait_does_not_hold_target_registry() {
        let root_url = "fixture://frame-event-lock.test/root";
        let parent_url = "fixture://frame-event-lock.test/parent";
        let blocked_url = "fixture://frame-event-lock.test/blocked";
        let source_url = "fixture://frame-event-lock.test/source";
        let backend =
            initialized_fixture_backend(root_url, &[parent_url, blocked_url, source_url]).await;
        let config = backend
            .lock_engine_raw(BackendOperation::Script)
            .await
            .expect("active engine lock must be available")
            .config()
            .clone();
        let root_frame_id = backend
            .active_frame_id()
            .expect("active root frame must exist");
        let parent_id = format!("{root_frame_id}:frame-1-parent");
        let blocked_id = format!("{root_frame_id}:frame-2-blocked");
        let source_id = format!("{root_frame_id}:frame-3-source");
        let parent = lifecycle_test_engine(config.clone(), parent_url, &parent_id).await;
        let blocked = lifecycle_test_engine(config.clone(), blocked_url, &blocked_id).await;
        let source = lifecycle_test_engine(config, source_url, &source_id).await;
        let parent_owner = std::sync::Arc::new(tokio::sync::Mutex::new(parent));
        let blocked_owner = std::sync::Arc::new(tokio::sync::Mutex::new(blocked));
        let source_owner = std::sync::Arc::new(tokio::sync::Mutex::new(source));
        let effects = std::sync::Arc::clone(&source_owner)
            .lock_owned()
            .await
            .effects_since(0)
            .expect("source effects must be readable")
            .effects;
        assert!(
            !effects.is_empty(),
            "initialized source frame must provide an event batch"
        );

        {
            let mut targets = backend
                .lock_targets(BackendOperation::Script)
                .expect("target registry must be available");
            targets.active_frames.parked.insert(
                parent_id.clone(),
                NativeParkedFrame {
                    engine: parent_owner,
                    parent_id: Some(root_frame_id),
                    owner_node_index: Some(1),
                    sandboxed_modals: false,
                },
            );
            targets.active_frames.parked.insert(
                blocked_id.clone(),
                NativeParkedFrame {
                    engine: blocked_owner.clone(),
                    parent_id: Some(parent_id.clone()),
                    owner_node_index: Some(1),
                    sandboxed_modals: false,
                },
            );
            targets.active_frames.parked.insert(
                source_id.clone(),
                NativeParkedFrame {
                    engine: source_owner,
                    parent_id: Some(parent_id.clone()),
                    owner_node_index: Some(2),
                    sandboxed_modals: false,
                },
            );
        }

        let blocked_guard = blocked_owner.lock_owned().await;
        let event_backend = NativeEngineBackend {
            inner: std::sync::Arc::clone(&backend.inner),
            pump_handle: true,
        };
        let mut event_task = tokio::spawn(async move {
            event_backend
                .dispatch_frame_events_to_parent_route(
                    NativeFrameRoute::ActiveParked,
                    &parent_id,
                    &source_id,
                    &effects,
                )
                .await
        });
        assert!(
            tokio::time::timeout(std::time::Duration::from_millis(25), &mut event_task)
                .await
                .is_err(),
            "parent event projection must wait for the locked sibling frame owner"
        );
        assert!(
            backend.inner.targets.try_lock().is_ok(),
            "parent event projection must release target state before waiting on child owners"
        );

        drop(blocked_guard);
        // These synthetic frames have no matching iframe elements in their
        // parent document, so this regression asserts lock liveness only.
        let _route_result =
            tokio::time::timeout(std::time::Duration::from_secs(3), &mut event_task)
                .await
                .expect("parent event projection must resume after the child owner is released")
                .expect("parent event task must complete");
        backend
            .close_all()
            .await
            .expect("fixture owners must close");
    }

    #[tokio::test]
    async fn service_worker_sync_owner_wait_does_not_hold_target_registry() {
        let backend = initialized_fixture_backend(
            "fixture://service-worker-sync-lock.test/root",
            &["fixture://service-worker-sync-lock.test/parked"],
        )
        .await;
        let target = backend
            .create_target("fixture://service-worker-sync-lock.test/parked")
            .await
            .expect("parked fixture target must initialize");
        let parked_owner = {
            let targets = backend
                .lock_targets(BackendOperation::Contexts)
                .expect("target registry must be available");
            std::sync::Arc::clone(
                &targets
                    .parked
                    .get(&target.id)
                    .expect("created target must remain parked")
                    .engine,
            )
        };
        let parked_guard = parked_owner.lock_owned().await;
        let sync_backend = NativeEngineBackend {
            inner: std::sync::Arc::clone(&backend.inner),
            pump_handle: true,
        };
        let mut sync_task =
            std::pin::pin!(sync_backend.synchronize_native_service_worker_clients());

        assert!(
            tokio::time::timeout(std::time::Duration::from_millis(25), sync_task.as_mut(),)
                .await
                .is_err(),
            "ServiceWorker synchronization must wait for the parked owner"
        );
        let expected_next_frame_number = {
            let mut targets = backend.inner.targets.try_lock().expect(
                "ServiceWorker synchronization must release the target registry before owner waits",
            );
            targets.active_frames.next_frame_number += 1;
            targets.active_frames.next_frame_number
        };

        drop(parked_guard);
        tokio::time::timeout(std::time::Duration::from_secs(3), sync_task.as_mut())
            .await
            .expect("ServiceWorker synchronization must resume after owner release")
            .expect("fixture target client synchronization must succeed");
        let targets = backend
            .lock_targets(BackendOperation::Contexts)
            .expect("target registry must remain available after synchronization");
        assert_eq!(
            targets.active_frames.next_frame_number, expected_next_frame_number,
            "synchronization must discard the stale reconciliation snapshot and retry against current topology"
        );
        drop(targets);
        backend
            .close_all()
            .await
            .expect("fixture owners must close");
    }

    #[tokio::test]
    async fn service_worker_sync_retries_topology_drift_during_publication() {
        let backend = initialized_fixture_backend(
            "fixture://service-worker-sync-publication.test/root",
            &["fixture://service-worker-sync-publication.test/parked"],
        )
        .await;
        backend
            .create_target("fixture://service-worker-sync-publication.test/parked")
            .await
            .expect("parked fixture target must initialize");

        let hook = Arc::new(NativeServiceWorkerPublicationTestHook {
            reached: tokio::sync::Notify::new(),
            resume: tokio::sync::Notify::new(),
        });
        *backend
            .inner
            .service_worker_client_publication_hook
            .lock()
            .expect("publication hook lock must be available") = Some(Arc::clone(&hook));
        let sync_backend = NativeEngineBackend {
            inner: Arc::clone(&backend.inner),
            pump_handle: true,
        };
        let mut sync_future = Box::pin(sync_backend.synchronize_native_service_worker_clients());
        tokio::time::timeout(std::time::Duration::from_secs(3), async {
            tokio::select! {
                result = sync_future.as_mut() => {
                    panic!("synchronization ended before publication hook: {result:?}");
                }
                _ = hook.reached.notified() => {}
            }
        })
        .await
        .expect("publication must reach its first owner update");

        let expected_next_frame_number = {
            let mut targets = backend
                .lock_targets(BackendOperation::Contexts)
                .expect("target registry must remain available during publication");
            targets.active_frames.next_frame_number += 1;
            targets.active_frames.next_frame_number
        };
        hook.resume.notify_one();

        tokio::time::timeout(std::time::Duration::from_secs(3), sync_future.as_mut())
            .await
            .expect("stale publication must retry against current topology")
            .expect("ServiceWorker client synchronization must converge");
        let targets = backend
            .lock_targets(BackendOperation::Contexts)
            .expect("target registry must remain available after retry");
        assert_eq!(
            targets.active_frames.next_frame_number, expected_next_frame_number,
            "the retry must preserve topology changed during client publication"
        );
        drop(targets);
        backend
            .close_all()
            .await
            .expect("fixture owners must close");
    }

    #[tokio::test]
    async fn shutdown_drops_the_in_flight_async_effect_operation() {
        struct DropSignal(std::sync::Arc<std::sync::atomic::AtomicBool>);

        impl Drop for DropSignal {
            fn drop(&mut self) {
                self.0.store(true, std::sync::atomic::Ordering::Release);
            }
        }

        let event_notify = std::sync::Arc::new(tokio::sync::Notify::new());
        let task_event_notify = std::sync::Arc::clone(&event_notify);
        let stop_notify = std::sync::Arc::new(tokio::sync::Notify::new());
        let task_notify = std::sync::Arc::clone(&stop_notify);
        let owner_lock = std::sync::Arc::new(tokio::sync::Mutex::new(()));
        let task_owner_lock = std::sync::Arc::clone(&owner_lock);
        let dropped = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        let task_dropped = std::sync::Arc::clone(&dropped);
        let (started_tx, started_rx) = tokio::sync::oneshot::channel();
        let (event_seen_tx, event_seen_rx) = tokio::sync::oneshot::channel();
        let operation = async move {
            let _owner_guard = task_owner_lock.lock_owned().await;
            let _drop_signal = DropSignal(task_dropped);
            let _ = started_tx.send(());
            task_event_notify.notified().await;
            let _ = event_seen_tx.send(());
            std::future::pending::<()>().await;
        };
        let task = tokio::spawn(async move {
            super::run_native_async_effect_pump_operation(&task_notify, operation).await
        });
        started_rx
            .await
            .expect("in-flight operation must start before shutdown");
        assert!(
            owner_lock.try_lock().is_err(),
            "the operation must retain its owner lock while suspended"
        );

        event_notify.notify_one();
        event_seen_rx
            .await
            .expect("ordinary owner event must wake the in-flight operation");
        assert!(
            !task.is_finished(),
            "ordinary owner events must not cancel an in-flight owner turn"
        );
        stop_notify.notify_one();
        assert!(task.await.expect("pump operation task must join").is_none());
        assert!(dropped.load(std::sync::atomic::Ordering::Acquire));
        assert!(
            owner_lock.try_lock().is_ok(),
            "shutdown cancellation must release the owner lock"
        );
    }

    #[tokio::test]
    async fn dropping_runtime_backend_stops_pump_while_internal_handle_is_alive() {
        let backend = NativeEngineBackend::new(NativeEngineConfig::default())
            .expect("native backend must construct");
        backend
            .start_async_effect_pump()
            .expect("runtime-owned pump must start");
        let inner = std::sync::Arc::clone(&backend.inner);
        let internal_handle = NativeEngineBackend {
            inner: std::sync::Arc::clone(&inner),
            pump_handle: true,
        };

        drop(backend);
        assert!(
            inner
                .async_effect_pump_stopped
                .load(std::sync::atomic::Ordering::Acquire),
            "dropping the runtime owner must signal stop before internal references disappear"
        );
        drop(internal_handle);

        let task = inner
            .async_effect_pump_task
            .lock()
            .expect("pump task slot must remain available")
            .take()
            .expect("started pump task must be retained");
        tokio::time::timeout(std::time::Duration::from_secs(1), task)
            .await
            .expect("dropped runtime backend must stop the pump promptly")
            .expect("pump task must join cleanly");
    }

    async fn lifecycle_test_engine(
        config: NativeEngineConfig,
        url: &str,
        frame_id: &str,
    ) -> NativeEngine {
        let mut engine = NativeEngine::new_with_dialog_control(
            config.with_initial_url(url),
            NativeDialogControlPlane::default(),
        )
        .unwrap();
        engine.set_frame_id(frame_id.to_owned());
        engine.initialize_async().await.unwrap();
        engine
    }

    #[tokio::test]
    async fn native_document_adoption_preflight_failures_leave_both_owners_unchanged() {
        let source_frame_id = "native-context:main";
        let destination_frame_id = "native-context:frame-1";
        let config = NativeEngineConfig::default()
            .with_fixture(
                "fixture://adoption-transaction.test/source",
                "<main><p id='source'>source</p></main>",
            )
            .unwrap()
            .with_fixture(
                "fixture://adoption-transaction.test/destination",
                "<main><p id='destination'>destination</p></main>",
            )
            .unwrap();
        let mut source = lifecycle_test_engine(
            config.clone(),
            "fixture://adoption-transaction.test/source",
            source_frame_id,
        )
        .await;
        let mut destination = lifecycle_test_engine(
            config,
            "fixture://adoption-transaction.test/destination",
            destination_frame_id,
        )
        .await;
        let source_before = source.document_transfer_draft();
        let destination_before = destination.document_transfer_draft();
        let transfers = [NativeNodeSubtreeTransfer::empty(1)];

        assert!(
            super::coordinate_native_document_adoption(
                &mut source,
                &mut destination,
                source_frame_id,
                destination_frame_id,
                source_before.generation().saturating_add(1),
                destination_before.generation(),
                &transfers,
            )
            .await
            .is_err()
        );
        assert_eq!(source.document_transfer_draft(), source_before);
        assert_eq!(destination.document_transfer_draft(), destination_before);

        assert!(
            super::coordinate_native_document_adoption(
                &mut source,
                &mut destination,
                source_frame_id,
                destination_frame_id,
                source_before.generation(),
                destination_before.generation(),
                &transfers,
            )
            .await
            .is_err()
        );
        assert_eq!(source.document_transfer_draft(), source_before);
        assert_eq!(destination.document_transfer_draft(), destination_before);

        source.close_async().await.unwrap();
        destination.close_async().await.unwrap();
    }

    #[test]
    fn iframe_sandboxed_modals_uses_ascii_tokens_and_preserves_inheritance() {
        assert!(!iframe_sandboxed_modals(false, None));
        assert!(iframe_sandboxed_modals(false, Some("allow-scripts")));
        assert!(!iframe_sandboxed_modals(
            false,
            Some("allow-scripts\tALLOW-MODALS")
        ));
        assert!(iframe_sandboxed_modals(true, Some("allow-modals")));
    }

    #[tokio::test]
    async fn native_frame_tree_lifecycle_checks_preorder_and_unloads_postorder() {
        let config = NativeEngineConfig::default()
            .with_fixture(
                "fixture://lifecycle-tree.test/root",
                "<script>globalThis.trace = []; addEventListener('beforeunload', event => { trace.push('before'); event.preventDefault(); event.returnValue = 'ignored'; }); addEventListener('pagehide', () => trace.push('pagehide')); addEventListener('unload', () => trace.push('unload'));</script><title>Root</title>",
            )
            .unwrap()
            .with_fixture(
                "fixture://lifecycle-tree.test/child",
                "<script>globalThis.trace = []; addEventListener('beforeunload', event => { trace.push('before'); event.preventDefault(); event.returnValue = 'ignored'; }); addEventListener('pagehide', () => trace.push('pagehide')); addEventListener('unload', () => trace.push('unload'));</script><title>Child</title>",
            )
            .unwrap()
            .with_fixture(
                "fixture://lifecycle-tree.test/grandchild",
                "<script>globalThis.trace = []; addEventListener('beforeunload', event => { trace.push('before'); event.preventDefault(); event.returnValue = 'ignored'; }); addEventListener('pagehide', () => trace.push('pagehide')); addEventListener('unload', () => trace.push('unload'));</script><title>Grandchild</title>",
            )
            .unwrap();
        let root_id = "native-context:main";
        let child_id = "native-context:frame-1";
        let grandchild_id = "native-context:frame-2";
        let mut root = lifecycle_test_engine(
            config.clone(),
            "fixture://lifecycle-tree.test/root",
            root_id,
        )
        .await;
        let child = lifecycle_test_engine(
            config.clone(),
            "fixture://lifecycle-tree.test/child",
            child_id,
        )
        .await;
        let grandchild = lifecycle_test_engine(
            config,
            "fixture://lifecycle-tree.test/grandchild",
            grandchild_id,
        )
        .await;
        let mut frames = NativeFrameState::new("native-context");
        frames.parked.insert(
            child_id.into(),
            NativeParkedFrame {
                engine: std::sync::Arc::new(tokio::sync::Mutex::new(child)),
                parent_id: Some(root_id.into()),
                owner_node_index: Some(1),
                sandboxed_modals: false,
            },
        );
        frames.parked.insert(
            grandchild_id.into(),
            NativeParkedFrame {
                engine: std::sync::Arc::new(tokio::sync::Mutex::new(grandchild)),
                parent_id: Some(child_id.into()),
                owner_node_index: Some(2),
                sandboxed_modals: false,
            },
        );

        let result =
            dispatch_native_frame_tree_lifecycle(&mut root, &mut frames, root_id, false, None)
                .await
                .unwrap();
        assert!(result.allowed);
        let observed = result
            .effects
            .iter()
            .map(|frame_effects| frame_effects.frame_id.as_str())
            .collect::<Vec<_>>();
        assert_eq!(
            observed,
            vec![
                root_id,
                child_id,
                grandchild_id,
                grandchild_id,
                child_id,
                root_id,
            ]
        );

        assert_eq!(
            root.evaluate_async("trace").await.unwrap(),
            serde_json::json!(["before", "pagehide", "unload"])
        );
        let child_owner = std::sync::Arc::clone(&frames.parked.get(child_id).unwrap().engine);
        assert_eq!(
            child_owner
                .lock_owned()
                .await
                .evaluate_async("trace")
                .await
                .unwrap(),
            serde_json::json!(["before", "pagehide", "unload"])
        );
        let grandchild_owner =
            std::sync::Arc::clone(&frames.parked.get(grandchild_id).unwrap().engine);
        assert_eq!(
            grandchild_owner
                .lock_owned()
                .await
                .evaluate_async("trace")
                .await
                .unwrap(),
            serde_json::json!(["before", "pagehide", "unload"])
        );

        root.close_async().await.unwrap();
        for (_, frame) in frames.parked {
            frame.engine.lock_owned().await.close_async().await.unwrap();
        }
    }

    #[tokio::test]
    async fn native_frame_lifecycle_includes_the_selected_descendant_of_parked_ancestor() {
        let config = NativeEngineConfig::default()
            .with_fixture(
                "fixture://selected-descendant.test/root",
                "<title>Root</title>",
            )
            .unwrap()
            .with_fixture(
                "fixture://selected-descendant.test/child",
                "<script>globalThis.trace = []; addEventListener('beforeunload', event => { trace.push('before'); event.preventDefault(); event.returnValue = 'ignored'; }); addEventListener('pagehide', () => trace.push('pagehide')); addEventListener('unload', () => trace.push('unload'));</script><title>Child</title>",
            )
            .unwrap();
        let root_id = "native-context:main";
        let child_id = "native-context:frame-1";
        let root = lifecycle_test_engine(
            config.clone(),
            "fixture://selected-descendant.test/root",
            root_id,
        )
        .await;
        let child =
            lifecycle_test_engine(config, "fixture://selected-descendant.test/child", child_id)
                .await;
        let mut frames = NativeFrameState::new("native-context");
        frames.parked.insert(
            root_id.into(),
            NativeParkedFrame {
                engine: std::sync::Arc::new(tokio::sync::Mutex::new(root)),
                parent_id: None,
                owner_node_index: None,
                sandboxed_modals: false,
            },
        );
        frames.active_frame_id = child_id.into();
        frames.active_parent_id = Some(root_id.into());
        frames.active_owner_node_index = Some(1);
        let mut active_engine = child;
        activate_parked_frame_for_navigation(&mut frames, &mut active_engine, root_id)
            .await
            .unwrap();

        let root_sandboxed_modals = frames.active_sandboxed_modals;
        let result = dispatch_native_frame_tree_lifecycle(
            &mut active_engine,
            &mut frames,
            root_id,
            root_sandboxed_modals,
            None,
        )
        .await
        .unwrap();
        assert!(result.allowed);
        let child_owner = std::sync::Arc::clone(&frames.parked.get(child_id).unwrap().engine);
        assert_eq!(
            child_owner
                .lock_owned()
                .await
                .evaluate_async("trace")
                .await
                .unwrap(),
            serde_json::json!(["before", "pagehide", "unload"])
        );
        assert_eq!(frames.active_frame_id, root_id);
        assert!(frames.parked.contains_key(child_id));
        let parked_child = frames.parked.remove(child_id).unwrap();
        parked_child
            .engine
            .lock_owned()
            .await
            .close_async()
            .await
            .unwrap();
        active_engine.close_async().await.unwrap();
    }

    #[test]
    fn native_browser_effect_sources_round_robin_without_starvation() {
        let mut cursor = NativeBrowserEffectSource::Popup;
        let mut all_ready = || {
            next_ready_native_browser_effect_source(
                &mut cursor,
                NativeBrowserEffectReadiness {
                    popup: true,
                    message: true,
                    navigation: true,
                    close: true,
                    service_worker_open_window: true,
                    service_worker_client_message: true,
                    page_message_port: true,
                },
            )
        };

        assert_eq!(all_ready(), Some(NativeBrowserEffectSource::Popup));
        assert_eq!(all_ready(), Some(NativeBrowserEffectSource::Message));
        assert_eq!(all_ready(), Some(NativeBrowserEffectSource::Navigation));
        assert_eq!(all_ready(), Some(NativeBrowserEffectSource::Close));
        assert_eq!(
            all_ready(),
            Some(NativeBrowserEffectSource::ServiceWorkerOpenWindow)
        );
        assert_eq!(
            all_ready(),
            Some(NativeBrowserEffectSource::ServiceWorkerClientMessage)
        );
        assert_eq!(
            all_ready(),
            Some(NativeBrowserEffectSource::PageMessagePort)
        );
        assert_eq!(all_ready(), Some(NativeBrowserEffectSource::Popup));
    }

    #[test]
    fn native_browser_effect_sources_skip_empty_queues_and_resume_rotation() {
        let mut cursor = NativeBrowserEffectSource::Popup;

        assert_eq!(
            next_ready_native_browser_effect_source(
                &mut cursor,
                NativeBrowserEffectReadiness {
                    popup: false,
                    message: true,
                    navigation: false,
                    close: true,
                    service_worker_open_window: false,
                    service_worker_client_message: false,
                    page_message_port: false
                }
            ),
            Some(NativeBrowserEffectSource::Message)
        );
        assert_eq!(
            next_ready_native_browser_effect_source(
                &mut cursor,
                NativeBrowserEffectReadiness {
                    popup: false,
                    message: false,
                    navigation: false,
                    close: true,
                    service_worker_open_window: false,
                    service_worker_client_message: false,
                    page_message_port: false
                }
            ),
            Some(NativeBrowserEffectSource::Close)
        );
        assert_eq!(
            next_ready_native_browser_effect_source(
                &mut cursor,
                NativeBrowserEffectReadiness {
                    popup: true,
                    message: false,
                    navigation: false,
                    close: false,
                    service_worker_open_window: false,
                    service_worker_client_message: false,
                    page_message_port: false
                }
            ),
            Some(NativeBrowserEffectSource::Popup)
        );
        assert_eq!(
            next_ready_native_browser_effect_source(
                &mut cursor,
                NativeBrowserEffectReadiness {
                    popup: false,
                    message: false,
                    navigation: false,
                    close: false,
                    service_worker_open_window: false,
                    service_worker_client_message: false,
                    page_message_port: false
                },
            ),
            None
        );
    }
}
