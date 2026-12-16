//! Shared-browser target control plane.
//!
//! A control-only browser session is the sole browser-level auto-attacher for
//! one shared Chromium instance. It assigns paused page targets to registered
//! lanes through opener chains, arms the lane's network policy on its own
//! target session, and only then resumes the target.

use super::*;

const CONTROL_MAX_LANES: usize = 64;
const CONTROL_MAX_TARGETS: usize = 256;
const CONTROL_OPENER_CHAIN_LIMIT: usize = 32;
const CONTROL_REGISTER_TIMEOUT: Duration = Duration::from_secs(3);
const CONTROL_RELEASE_TIMEOUT: Duration = Duration::from_secs(5);
const CONTROL_NAVIGATION_COMMIT_TIMEOUT: Duration = Duration::from_secs(3);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ControlTargetStatus {
    Paused,
    Released,
    Failed,
}

#[derive(Clone)]
struct ControlledTarget {
    session_id: String,
    lane_id: Option<String>,
    status: ControlTargetStatus,
}

struct ControlledLane {
    roots: HashSet<String>,
    policy: BrowserPolicy,
}

#[derive(Default)]
struct ControlState {
    lanes: HashMap<String, ControlledLane>,
    target_lanes: HashMap<String, String>,
    target_openers: HashMap<String, String>,
    targets: HashMap<String, ControlledTarget>,
}

#[derive(Clone)]
struct ControlPlaneHandle {
    cdp: CdpClient,
    state: Arc<Mutex<ControlState>>,
    release_lock: Arc<Mutex<()>>,
}

pub(crate) struct BrowserControlPlane {
    handle: ControlPlaneHandle,
    worker: tokio::task::JoinHandle<()>,
}

pub(crate) struct ControlLanePolicyInput {
    pub preset: Option<String>,
    pub allowed_hosts: Vec<String>,
    pub denied_hosts: Vec<String>,
    pub initial_url: Option<String>,
}

impl BrowserControlPlane {
    pub(crate) fn start(cdp: CdpClient) -> Self {
        let handle = ControlPlaneHandle {
            cdp,
            state: Arc::new(Mutex::new(ControlState::default())),
            release_lock: Arc::new(Mutex::new(())),
        };
        let mut events = handle.cdp.subscribe_events_with_params();
        let worker_handle = handle.clone();
        let worker = tokio::spawn(async move {
            loop {
                match events.recv().await {
                    Ok(event) => handle_control_event(&worker_handle, event).await,
                    Err(tokio::sync::broadcast::error::RecvError::Lagged(count)) => {
                        // Missing control-plane events is safe rather than permissive:
                        // unobserved targets stay paused and their requests stay held.
                        tracing::warn!(
                            dropped_events = count,
                            "browser target control event stream lagged"
                        );
                    }
                    Err(tokio::sync::broadcast::error::RecvError::Closed) => break,
                }
            }
        });
        Self { handle, worker }
    }

    pub(crate) async fn register_lane(
        &self,
        lane_id: &str,
        root_target_id: &str,
        policy_input: ControlLanePolicyInput,
        workspace_root: &Path,
    ) -> Result<(), String> {
        validate_control_lane_id(lane_id)?;
        validate_topology_id(root_target_id).map_err(|error| error.to_string())?;
        let policy_initial_url = policy_input.initial_url.clone();
        let policy = control_lane_policy(policy_input, workspace_root)?;
        {
            let mut state = self.handle.state.lock().await;
            if !state.lanes.contains_key(lane_id) && state.lanes.len() >= CONTROL_MAX_LANES {
                return Err("browser control plane lane limit exceeded".into());
            }
            let lane = state
                .lanes
                .entry(lane_id.to_owned())
                .or_insert_with(|| ControlledLane {
                    roots: HashSet::new(),
                    policy: policy.clone(),
                });
            lane.policy = policy;
            lane.roots.insert(root_target_id.to_owned());
            if state.target_lanes.len() >= CONTROL_MAX_TARGETS
                && !state.target_lanes.contains_key(root_target_id)
            {
                return Err("browser control plane target limit exceeded".into());
            }
            state
                .target_lanes
                .insert(root_target_id.to_owned(), lane_id.to_owned());
            let target_ids = state.targets.keys().cloned().collect::<Vec<_>>();
            for target_id in target_ids {
                if state
                    .targets
                    .get(&target_id)
                    .is_some_and(|target| target.lane_id.is_none())
                    && let Some(owner) = resolve_control_lane(&mut state, &target_id)
                    && let Some(target) = state.targets.get_mut(&target_id)
                {
                    target.lane_id = Some(owner);
                }
            }
        }

        // Lane startup must not proceed until the root's auto-attached paused
        // session exists and has been armed/released. The event normally wins
        // this race, but registration is synchronous so there is no startup
        // window in which a lane can act on an unowned paused root.
        let deadline = tokio::time::Instant::now() + CONTROL_REGISTER_TIMEOUT;
        loop {
            let known = self
                .handle
                .state
                .lock()
                .await
                .targets
                .contains_key(root_target_id);
            if known {
                break;
            }
            if tokio::time::Instant::now() >= deadline {
                fail_closed_target(&self.handle, root_target_id).await;
                return Err("browser control plane did not observe the lane root target".into());
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        release_control_target(&self.handle, root_target_id, policy_initial_url.as_deref())
            .await
            .map_err(|error| {
                format!("browser control plane could not release the lane root: {error}")
            })
    }

    pub(crate) async fn unregister_lane(&self, lane_id: &str) -> Result<usize, String> {
        validate_control_lane_id(lane_id)?;
        // If a release is in progress, let it reach a terminal state before
        // tearing the lane down. Closing the target first could otherwise race
        // the resume and leave an unowned running page.
        let _release_guard = self.handle.release_lock.lock().await;
        let targets = {
            let mut state = self.handle.state.lock().await;
            let Some(_lane) = state.lanes.remove(lane_id) else {
                return Ok(0);
            };
            let target_ids = state
                .target_lanes
                .iter()
                .filter_map(|(target, lane)| (lane == lane_id).then_some(target.clone()))
                .collect::<Vec<_>>();
            for target_id in &target_ids {
                state.target_lanes.remove(target_id);
                state.target_openers.remove(target_id);
                state.targets.remove(target_id);
            }
            target_ids
        };
        let mut closed = 0_usize;
        for target_id in &targets {
            if close_control_target(&self.handle.cdp, target_id).await {
                closed += 1;
            }
        }
        Ok(closed)
    }

    pub(crate) async fn target_state(
        &self,
        lane_id: &str,
        target_id: &str,
    ) -> Result<&'static str, String> {
        validate_control_lane_id(lane_id)?;
        validate_topology_id(target_id).map_err(|error| error.to_string())?;
        let state = self.handle.state.lock().await;
        let Some(target) = state.targets.get(target_id) else {
            return Ok("unknown");
        };
        if target.lane_id.as_deref() != Some(lane_id) {
            return Err("target is not assigned to the requesting lane".into());
        }
        Ok(match target.status {
            ControlTargetStatus::Paused => "paused",
            ControlTargetStatus::Released => "released",
            ControlTargetStatus::Failed => "failed",
        })
    }

    pub(crate) async fn shutdown(self) {
        self.worker.abort();
    }
}

impl CdpBrowserSession {
    pub(crate) fn control_plane(&self) -> Option<&BrowserControlPlane> {
        self.control_plane.as_ref()
    }
}

fn validate_control_lane_id(lane_id: &str) -> Result<(), String> {
    if lane_id.is_empty() || lane_id.len() > 128 {
        return Err("browser control lane id must be 1..=128 bytes".into());
    }
    if !lane_id
        .chars()
        .all(|character| character.is_ascii_alphanumeric() || "-_".contains(character))
    {
        return Err(
            "browser control lane id may contain only ASCII letters, numbers, '-' and '_'".into(),
        );
    }
    Ok(())
}

fn control_lane_policy(
    input: ControlLanePolicyInput,
    workspace_root: &Path,
) -> Result<BrowserPolicy, String> {
    let preset_name = input.preset.as_deref().unwrap_or("development");
    let preset = preset_name
        .parse::<crate::browser::policy::PolicyPreset>()
        .map_err(|error| error.to_string())?;
    if matches!(
        preset,
        crate::browser::policy::PolicyPreset::Polite
            | crate::browser::policy::PolicyPreset::Hardened
            | crate::browser::policy::PolicyPreset::UntrustedMcp
    ) {
        return Err(
            "browser control plane cannot enforce polite, hardened, or untrusted navigation policy inside a shared browser"
                .into(),
        );
    }
    let policy = match preset {
        crate::browser::policy::PolicyPreset::Development => {
            BrowserPolicy::development(workspace_root)
        }
        crate::browser::policy::PolicyPreset::Ci => BrowserPolicy::ci(workspace_root),
        crate::browser::policy::PolicyPreset::Polite
        | crate::browser::policy::PolicyPreset::Hardened
        | crate::browser::policy::PolicyPreset::UntrustedMcp => {
            unreachable!()
        }
    }
    .map_err(|error| error.to_string())?
    .with_host_rules(input.allowed_hosts, input.denied_hosts)
    .map_err(|error| error.to_string())?;
    Ok(policy)
}

async fn handle_control_event(
    handle: &ControlPlaneHandle,
    event: crate::browser::cdp::CdpEventWithParams,
) {
    match event.method.as_str() {
        "Target.targetCreated" => {
            let info = &event.params["targetInfo"];
            if info["type"].as_str() != Some("page") {
                return;
            }
            let (Some(target_id), Some(opener_id)) =
                (info["targetId"].as_str(), info["openerId"].as_str())
            else {
                return;
            };
            handle
                .state
                .lock()
                .await
                .target_openers
                .insert(target_id.to_owned(), opener_id.to_owned());
        }
        "Target.attachedToTarget" => {
            let info = &event.params["targetInfo"];
            if info["type"].as_str() != Some("page") || event.params["waitingForDebugger"] != true {
                return;
            }
            let (Some(target_id), Some(session_id)) = (
                info["targetId"].as_str(),
                event.params["sessionId"].as_str(),
            ) else {
                return;
            };
            if validate_topology_id(target_id).is_err() || validate_topology_id(session_id).is_err()
            {
                return;
            }
            let opener_id = info["openerId"].as_str();
            let spawn = {
                let mut state = handle.state.lock().await;
                if let Some(opener_id) = opener_id {
                    state
                        .target_openers
                        .insert(target_id.to_owned(), opener_id.to_owned());
                }
                if state.targets.len() >= CONTROL_MAX_TARGETS
                    && !state.targets.contains_key(target_id)
                {
                    drop(state);
                    fail_closed_target(handle, target_id).await;
                    return;
                }
                let lane_id = resolve_control_lane(&mut state, target_id);
                let already_known = state.targets.contains_key(target_id);
                state.targets.insert(
                    target_id.to_owned(),
                    ControlledTarget {
                        session_id: session_id.to_owned(),
                        lane_id: lane_id.clone(),
                        status: ControlTargetStatus::Paused,
                    },
                );
                lane_id.as_ref().is_some_and(|lane| {
                    !already_known
                        && !state
                            .lanes
                            .get(lane)
                            .is_some_and(|lane| lane.roots.contains(target_id))
                })
            };
            if spawn {
                spawn_control_release(handle, target_id);
            }
        }
        "Target.targetDestroyed" => {
            if let Some(target_id) = event.params["targetId"].as_str() {
                let mut state = handle.state.lock().await;
                state.targets.remove(target_id);
                state.target_lanes.remove(target_id);
                state.target_openers.remove(target_id);
                for lane in state.lanes.values_mut() {
                    lane.roots.remove(target_id);
                }
            }
        }
        "Fetch.requestPaused" => handle_control_fetch(handle, &event).await,
        _ => {}
    }
}

fn resolve_control_lane(state: &mut ControlState, target_id: &str) -> Option<String> {
    let mut cursor = Some(target_id.to_owned());
    for _ in 0..CONTROL_OPENER_CHAIN_LIMIT {
        let current = cursor?;
        if let Some(lane_id) = state.target_lanes.get(&current) {
            if state.lanes.contains_key(lane_id) {
                let lane_id = lane_id.clone();
                state
                    .target_lanes
                    .insert(target_id.to_owned(), lane_id.clone());
                return Some(lane_id);
            }
            return None;
        }
        cursor = state.target_openers.get(&current).cloned();
    }
    None
}

fn spawn_control_release(handle: &ControlPlaneHandle, target_id: &str) {
    let handle = handle.clone();
    let target_id = target_id.to_owned();
    tokio::spawn(async move {
        let _ = release_control_target(&handle, &target_id, None).await;
    });
}

async fn release_control_target(
    handle: &ControlPlaneHandle,
    target_id: &str,
    initial_url: Option<&str>,
) -> Result<(), String> {
    // Releases are serialized so registration cannot mistake another worker's
    // in-progress arming for readiness and two control events cannot race the
    // same paused renderer.
    let _release_guard = handle.release_lock.lock().await;
    let (session_id, policy) = {
        let state = handle.state.lock().await;
        let Some(target) = state.targets.get(target_id) else {
            return Err("target is not controlled by the browser control plane".into());
        };
        match target.status {
            ControlTargetStatus::Released => return Ok(()),
            ControlTargetStatus::Failed => {
                return Err("target was closed because control arming failed".into());
            }
            ControlTargetStatus::Paused => {}
        }
        let lane_id = target
            .lane_id
            .as_ref()
            .ok_or_else(|| "target has no registered owning lane".to_owned())?;
        let policy = state
            .lanes
            .get(lane_id)
            .map(|lane| lane.policy.clone())
            .ok_or_else(|| "target owning lane is no longer registered".to_owned())?;
        (target.session_id.clone(), policy)
    };

    let intercepted = policy.requires_network_interception();
    if intercepted {
        let arm_error = enable_fetch_for(&handle.cdp, &session_id)
            .await
            .err()
            .map(|error| error.to_string());
        if let Some(error) = arm_error {
            fail_closed_target(handle, target_id).await;
            return Err(format!("lane network policy could not be armed: {error}"));
        }
    }

    let mut navigation_events = initial_url
        .is_some()
        .then(|| handle.cdp.subscribe_events_with_params());
    if initial_url.is_some()
        && let Err(error) = handle
            .cdp
            .send_to_session(&session_id, "Page.enable", None)
            .await
    {
        let error = error.to_string();
        fail_closed_target(handle, target_id).await;
        return Err(format!(
            "initial target navigation observation could not be armed: {error}"
        ));
    }

    if let Some(url) = initial_url {
        let url = normalize_url(url);
        if url.len() > 8192 {
            fail_closed_target(handle, target_id).await;
            return Err("initial target URL exceeds the control-plane limit".into());
        }
        if intercepted && let Err(error) = policy.require_url(&url).await {
            let error = error.to_string();
            fail_closed_target(handle, target_id).await;
            return Err(format!(
                "initial target URL violates the lane network policy: {error}"
            ));
        }
        // Chrome accepts Page.navigate in the paused target but does not
        // answer it until after Runtime.runIfWaitingForDebugger. Queue it in
        // order on the same CDP connection, then resume; awaiting it here
        // would deadlock the control plane. Policy validation above is the
        // enforcement gate, and the ordered websocket guarantees navigation is
        // input before the resume command.
        if let Err(error) = handle.cdp.send_to_session_fire_and_forget(
            &session_id,
            "Page.navigate",
            Some(serde_json::json!({"url": url})),
        ) {
            let error = error.to_string();
            fail_closed_target(handle, target_id).await;
            return Err(format!(
                "initial target navigation could not be armed: {error}"
            ));
        }
    }

    let release = tokio::time::timeout(
        CONTROL_RELEASE_TIMEOUT,
        handle
            .cdp
            .send_to_session(&session_id, "Runtime.runIfWaitingForDebugger", None),
    )
    .await;
    match release {
        Ok(Ok(_)) => {
            if let Some(events) = navigation_events.as_mut()
                && let Err(error) = wait_for_control_frame_navigation(events, &session_id).await
            {
                fail_closed_target(handle, target_id).await;
                return Err(error);
            }
            {
                let mut state = handle.state.lock().await;
                if let Some(target) = state.targets.get_mut(target_id) {
                    target.status = ControlTargetStatus::Released;
                }
            }
            if !intercepted {
                // Policy-free targets do not need a second permanent control
                // session after the renderer is running. Intercepted targets
                // stay attached so the owner continues enforcing the lane's
                // exact network policy for redirects and subresources.
                let _ = handle
                    .cdp
                    .send_browser(
                        "Target.detachFromTarget",
                        Some(serde_json::json!({"sessionId": session_id})),
                    )
                    .await;
            }
            Ok(())
        }
        Ok(Err(error)) => {
            let error = error.to_string();
            fail_closed_target(handle, target_id).await;
            Err(format!("target resume failed: {error}"))
        }
        Err(_) => {
            fail_closed_target(handle, target_id).await;
            Err("target resume exceeded the control-plane deadline".into())
        }
    }
}

async fn handle_control_fetch(
    handle: &ControlPlaneHandle,
    event: &crate::browser::cdp::CdpEventWithParams,
) {
    let (Some(session_id), Some(request_id)) = (
        event.session_id.as_deref(),
        event.params["requestId"].as_str(),
    ) else {
        return;
    };
    let policy = {
        let state = handle.state.lock().await;
        state
            .targets
            .values()
            .find(|target| target.session_id == session_id)
            .and_then(|target| target.lane_id.as_deref())
            .and_then(|lane_id| state.lanes.get(lane_id))
            .map(|lane| lane.policy.clone())
    };
    let Some(policy) = policy else {
        // If control state was lost while a request was already paused, fail
        // that request rather than guessing that it is safe.
        let _ = handle
            .cdp
            .send_to_session(
                session_id,
                "Fetch.failRequest",
                Some(serde_json::json!({
                    "requestId": request_id,
                    "errorReason": "Aborted"
                })),
            )
            .await;
        return;
    };
    let url = event.params["request"]["url"].as_str().unwrap_or_default();
    let (method, params) = match policy.require_url(url).await {
        Ok(_) => (
            "Fetch.continueRequest",
            serde_json::json!({"requestId": request_id}),
        ),
        Err(_) => (
            "Fetch.failRequest",
            serde_json::json!({
                "requestId": request_id,
                "errorReason": "BlockedByClient"
            }),
        ),
    };
    let _ = handle
        .cdp
        .send_to_session(session_id, method, Some(params))
        .await;
}

async fn wait_for_control_frame_navigation(
    events: &mut tokio::sync::broadcast::Receiver<crate::browser::cdp::CdpEventWithParams>,
    session_id: &str,
) -> Result<(), String> {
    let deadline = tokio::time::Instant::now() + CONTROL_NAVIGATION_COMMIT_TIMEOUT;
    loop {
        let remaining = deadline.saturating_duration_since(tokio::time::Instant::now());
        if remaining.is_zero() {
            return Err("initial target navigation did not commit before the deadline".into());
        }
        match tokio::time::timeout(remaining, events.recv()).await {
            Ok(Ok(event)) => {
                let frame_url = event.params["frame"]["url"].as_str().unwrap_or_default();
                if event.method == "Page.frameNavigated"
                    && event.session_id.as_deref() == Some(session_id)
                    && event.params["frame"]["parentId"].is_null()
                    && !frame_url.is_empty()
                    && frame_url != "about:blank"
                {
                    return Ok(());
                }
            }
            Ok(Err(tokio::sync::broadcast::error::RecvError::Lagged(_))) => {
                return Err("initial target navigation events were dropped".into());
            }
            Ok(Err(tokio::sync::broadcast::error::RecvError::Closed)) => {
                return Err("browser control events closed during initial navigation".into());
            }
            Err(_) => {
                return Err("initial target navigation did not commit before the deadline".into());
            }
        }
    }
}

async fn close_control_target(cdp: &CdpClient, target_id: &str) -> bool {
    matches!(
        cdp.send_browser(
            "Target.closeTarget",
            Some(serde_json::json!({"targetId": target_id})),
        )
        .await,
        Ok(value) if value["success"] == true
    )
}

async fn fail_closed_target(handle: &ControlPlaneHandle, target_id: &str) {
    {
        let mut state = handle.state.lock().await;
        if let Some(target) = state.targets.get_mut(target_id) {
            target.status = ControlTargetStatus::Failed;
        }
    }
    let _ = close_control_target(&handle.cdp, target_id).await;
}
