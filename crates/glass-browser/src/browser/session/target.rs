//! Page target discovery, selection, and creation.
//!
//! Lists open page targets, creates new ones, and provides explicit
//! target selection for subsequent operations.

use super::*;

impl CdpBrowserSession {
    /// List all open page targets in the browser.
    ///
    /// Returns the target ID, URL, title, opener relationship, and whether
    /// each target is currently active. Capped at 32 targets.
    pub async fn list_targets(&self) -> BrowserResult<Vec<PageTargetInfo>> {
        let raw = self.cdp.send_browser("Target.getTargets", None).await?;
        let (active, scoped, scoped_seed) = {
            let topology = self.topology.lock().await;
            (
                topology.active_target_id.clone(),
                topology.scoped_root_target_id.is_some(),
                topology.scoped_target_ids.clone(),
            )
        };
        let scoped_ids = scoped.then(|| {
            expand_scoped_target_ids(
                &scoped_seed,
                raw["targetInfos"]
                    .as_array()
                    .map(Vec::as_slice)
                    .unwrap_or(&[]),
            )
        });
        let mut targets = Vec::new();
        for info in raw["targetInfos"].as_array().into_iter().flatten() {
            if info["type"].as_str() != Some("page") {
                continue;
            }
            let Some(id) = info["targetId"].as_str() else {
                continue;
            };
            validate_topology_id(id)?;
            if scoped_ids
                .as_ref()
                .is_some_and(|scoped_ids| !scoped_ids.contains(id))
            {
                continue;
            }
            if targets.len() == TOPOLOGY_MAX_TARGETS {
                return Err("page target limit exceeded".into());
            }
            targets.push(PageTargetInfo {
                id: id.to_string(),
                url: redact_diagnostic_url(info["url"].as_str().unwrap_or_default()),
                title: redact_diagnostic_text(info["title"].as_str().unwrap_or_default()),
                opener_id: retained_optional_topology_id(info["openerId"].as_str())?,
                active: active.as_deref() == Some(id),
            });
        }
        let mut topology = self.topology.lock().await;
        if let Some(scoped_ids) = scoped_ids
            && topology.scoped_root_target_id.is_some()
        {
            topology.scoped_target_ids = scoped_ids;
        }
        topology.targets = targets.clone();
        Ok(targets)
    }

    async fn adopt_scoped_target(&self, target_id: &str) {
        let mut topology = self.topology.lock().await;
        if topology.scoped_root_target_id.is_some() {
            topology.scoped_target_ids.insert(target_id.to_string());
        }
    }

    /// Return recent topology change events for diagnostic purposes.
    ///
    /// Each event includes a sequence number, kind (e.g. `targetCreated`),
    /// and the affected target/frame ID. Bounded to 64 recent events.
    pub async fn topology_events(&self) -> Vec<TopologyEventSummary> {
        self.topology.lock().await.events.iter().cloned().collect()
    }

    pub(crate) async fn route_identity(&self) -> BrowserResult<(String, String)> {
        if let Some(identity) = self.cdp.operation_identity() {
            return Ok(identity);
        }

        let topology = self.topology.lock().await;
        let (kind, message) = match (
            topology.active_target_id.as_ref(),
            topology.active_session_id.as_ref(),
            topology.active_frame_id.as_ref(),
        ) {
            (None, _, _) => (
                TopologyErrorKind::NoTargetSelected,
                "no active target is selected; call listTargets to discover available pages",
            ),
            (Some(_), None, _) => (
                TopologyErrorKind::NoPageSession,
                "active target has no CDP session; the session may need to be re-established",
            ),
            (Some(_), Some(_), None) => (
                TopologyErrorKind::StaleFrame,
                "active target has no selected frame; call listFrames and selectFrame",
            ),
            (Some(_), Some(_), Some(_)) => (
                TopologyErrorKind::RoutingLost,
                "active target/frame routing is unavailable; re-synchronize the session",
            ),
        };
        Err(TopologyError::new(kind, message).into())
    }

    pub(crate) async fn ensured_route_identity(&self) -> BrowserResult<(String, String)> {
        let route = self.route_identity().await.ok();
        let (active_frame_id, frame_is_child) = {
            let topology = self.topology.lock().await;
            let active_frame_id = topology.active_frame_id.clone();
            let frame_is_child = active_frame_id.as_deref().is_some_and(|frame_id| {
                topology
                    .frames
                    .iter()
                    .find(|frame| frame.id == frame_id)
                    .is_some_and(|frame| frame.parent_id.is_some())
            });
            (active_frame_id, frame_is_child)
        };
        let route_is_current = if let Some((target_id, frame_id)) = route.as_ref() {
            let topology = self.topology.lock().await;
            topology.active_target_id.as_deref() == Some(target_id.as_str())
                && topology.active_frame_id.as_deref() == Some(frame_id.as_str())
                && (!frame_is_child || self.cdp.current_context_id().is_some())
        } else {
            false
        };
        if route_is_current && let Some(route) = route {
            return Ok(route);
        }
        let frames = self.list_frames().await?;
        let frame_to_select = active_frame_id
            .as_deref()
            .and_then(|frame_id| frames.iter().find(|frame| frame.id == frame_id))
            .or_else(|| frames.iter().find(|frame| frame.parent_id.is_none()))
            .ok_or("active target returned no selectable frame")?;
        self.select_frame(&frame_to_select.id).await?;
        self.route_identity().await
    }

    /// Open a new page target navigating to the given URL.
    ///
    /// The URL is normalized and validated against the active policy.
    /// The new target is discoverable via [`list_targets`](Self::list_targets)
    /// but does not become the active target automatically.
    pub async fn create_target(&self, url: &str) -> BrowserResult<PageTargetInfo> {
        let url = normalize_url(url);
        // Attached shared-browser lanes create new roots as blank paused
        // targets so the owner can arm interception before any document
        // network request. A blank target itself uses no network; the owner
        // validates and performs the real initial navigation before release.
        if !(self.policy.isolate_attached_target() && url == "about:blank") {
            self.policy.require_url(&url).await?;
        }
        let result = self
            .cdp
            .send_browser("Target.createTarget", Some(serde_json::json!({"url": url})))
            .await?;
        let id = result["targetId"]
            .as_str()
            .ok_or("Target.createTarget returned no targetId")?;
        validate_topology_id(id)?;
        self.adopt_scoped_target(id).await;
        let targets = self.list_targets().await?;
        let target = targets
            .into_iter()
            .find(|target| target.id == id)
            .ok_or_else(|| -> Box<dyn Error> { "created target was not discoverable".into() })?;
        self.record_audit("attach", redact_diagnostic_url(&url));
        Ok(target)
    }

    /// Select a page target as the active context.
    ///
    /// Attaches to the target via CDP, selects its main frame, and detaches
    /// from the previously active target. Invalidates the observation cache.
    pub async fn select_target(&self, target_id: &str) -> BrowserResult<PageTargetInfo> {
        validate_topology_id(target_id)?;
        let target = self
            .list_targets()
            .await?
            .into_iter()
            .find(|target| target.id == target_id)
            .ok_or("page target was not found")?;
        // Re-read the authoritative URL immediately before attaching. The
        // public target snapshot is redacted, so policy must inspect the raw
        // browser value and cannot be bypassed by selecting an open page.
        let current_targets = self.cdp.send_browser("Target.getTargets", None).await?;
        let current_target = current_targets["targetInfos"]
            .as_array()
            .into_iter()
            .flatten()
            .find(|info| info["targetId"].as_str() == Some(target_id))
            .ok_or("page target disappeared before policy preflight")?;
        let current_url = current_target["url"]
            .as_str()
            .ok_or("page target returned no URL")?;
        // Shared-browser lanes can observe a control-mediated target while
        // its first navigation is between the blank document and committed
        // origin. Marble only forwards selection after the owner reports the
        // target released and network interception armed, so the transitional
        // empty/blank URL is safe; subsequent document and subresource
        // requests remain owner-enforced before they reach the network.
        if !(self.policy.isolate_attached_target()
            && (current_url.is_empty() || current_url == "about:blank"))
        {
            self.policy.require_existing_target_url(current_url)?;
        }
        let attached = self
            .cdp
            .send_browser(
                "Target.attachToTarget",
                Some(serde_json::json!({"targetId": target_id, "flatten": true})),
            )
            .await?;
        let new_session = attached["sessionId"]
            .as_str()
            .ok_or("Target.attachToTarget returned no sessionId")?
            .to_string();
        let attached_targets = match self.cdp.send_browser("Target.getTargets", None).await {
            Ok(targets) => targets,
            Err(error) => {
                let _ = self
                    .cdp
                    .send_browser(
                        "Target.detachFromTarget",
                        Some(serde_json::json!({"sessionId": new_session})),
                    )
                    .await;
                return Err(Box::new(error));
            }
        };
        let attached_target = match attached_targets["targetInfos"]
            .as_array()
            .into_iter()
            .flatten()
            .find(|info| info["targetId"].as_str() == Some(target_id))
        {
            Some(target) => target,
            None => {
                let _ = self
                    .cdp
                    .send_browser(
                        "Target.detachFromTarget",
                        Some(serde_json::json!({"sessionId": new_session})),
                    )
                    .await;
                return Err("attached target disappeared before URL verification".into());
            }
        };
        let attached_url = match attached_target["url"].as_str() {
            Some(url) => url,
            None => {
                let _ = self
                    .cdp
                    .send_browser(
                        "Target.detachFromTarget",
                        Some(serde_json::json!({"sessionId": new_session})),
                    )
                    .await;
                return Err("attached target returned no URL".into());
            }
        };
        if let Err(error) = self.policy.require_existing_target_url(attached_url) {
            let _ = self
                .cdp
                .send_browser(
                    "Target.detachFromTarget",
                    Some(serde_json::json!({"sessionId": new_session})),
                )
                .await;
            return Err(Box::new(error));
        }
        let old_session = self.topology.lock().await.active_session_id.clone();
        if let Err(error) = self.cdp.enable_observation_events_for(&new_session).await {
            let _ = self
                .cdp
                .send_browser(
                    "Target.detachFromTarget",
                    Some(serde_json::json!({"sessionId": new_session})),
                )
                .await;
            return Err(error.into());
        }
        if self.file_chooser_interception.load(Ordering::Relaxed)
            && let Err(error) = self
                .cdp
                .set_file_chooser_interception_for(&new_session, true)
                .await
        {
            let _ = self
                .cdp
                .send_browser(
                    "Target.detachFromTarget",
                    Some(serde_json::json!({"sessionId": new_session})),
                )
                .await;
            return Err(error.into());
        }
        if let Some(interception) = &self.policy_interception {
            if let Err(error) = enable_fetch_for(&self.cdp, &new_session).await {
                let _ = self
                    .cdp
                    .send_browser(
                        "Target.detachFromTarget",
                        Some(serde_json::json!({"sessionId": new_session})),
                    )
                    .await;
                return Err(error);
            }
            interception
                .sessions
                .lock()
                .await
                .insert(new_session.clone());
        }
        if let Err(error) = self
            .cdp
            .send_to_session(
                &new_session,
                "Target.setAutoAttach",
                Some(serde_json::json!({
                    "autoAttach": true,
                    "waitForDebuggerOnStart": self.policy.requires_network_interception(),
                    "flatten": true
                })),
            )
            .await
        {
            let _ = self
                .cdp
                .send_browser(
                    "Target.detachFromTarget",
                    Some(serde_json::json!({"sessionId": new_session})),
                )
                .await;
            return Err(error.into());
        }
        let prepared = async {
            let raw_frames = self
                .cdp
                .send_to_session(&new_session, "Page.getFrameTree", None)
                .await?;
            let mut frames = Vec::new();
            collect_frames(&raw_frames["frameTree"], None, None, &mut frames)?;
            let main_frame = frames
                .iter()
                .find(|frame| frame.parent_id.is_none())
                .ok_or("selected target returned no main frame")?
                .id
                .clone();
            Ok::<_, Box<dyn Error>>((frames, main_frame))
        }
        .await;
        let (mut frames, main_frame) = match prepared {
            Ok(prepared) => prepared,
            Err(error) => {
                let _ = self
                    .cdp
                    .send_browser(
                        "Target.detachFromTarget",
                        Some(serde_json::json!({"sessionId": new_session})),
                    )
                    .await;
                return Err(error);
            }
        };
        for frame in &mut frames {
            frame.active = frame.id == main_frame;
        }
        {
            let mut topology = self.topology.lock().await;
            topology.active_target_id = Some(target_id.to_string());
            topology.active_session_id = Some(new_session.clone());
            topology.active_target_session_id = Some(new_session.clone());
            topology.active_frame_id = Some(main_frame.clone());
            topology.frames = frames;
        }
        self.cdp.set_active_target_route(
            Some(target_id.to_string()),
            Some(new_session.clone()),
            Some(main_frame),
            None,
        );
        if let Some(old_session) = old_session {
            let _ = self
                .cdp
                .send_browser(
                    "Target.detachFromTarget",
                    Some(serde_json::json!({"sessionId": old_session})),
                )
                .await;
        }
        self.invalidate_observation().await;
        Ok(PageTargetInfo {
            active: true,
            ..target
        })
    }

    /// Close a page target by ID.
    ///
    /// If the closed target was the active target, the session's active
    /// target, session, and frame state are cleared.
    pub async fn close_target(&self, target_id: &str) -> BrowserResult<()> {
        validate_topology_id(target_id)?;
        {
            let mut topology = self.topology.lock().await;
            if !scoped_target_allowed(&mut topology, target_id, None) {
                return Err("page target was not found".into());
            }
        }
        let result = self
            .cdp
            .send_browser(
                "Target.closeTarget",
                Some(serde_json::json!({"targetId": target_id})),
            )
            .await?;
        if result["success"].as_bool() != Some(true) {
            return Err("Chrome refused to close target".into());
        }
        let mut topology = self.topology.lock().await;
        if topology.active_target_id.as_deref() == Some(target_id) {
            topology.active_target_id = None;
            topology.active_session_id = None;
            topology.active_target_session_id = None;
            topology.active_frame_id = None;
            topology.frames.clear();
            topology.frame_sessions.clear();
            topology.frame_parents.clear();
            self.cdp.set_active_target_route(None, None, None, None);
        }
        topology.targets.retain(|target| target.id != target_id);
        topology.scoped_target_ids.remove(target_id);
        Ok(())
    }
}
