//! Browser-profile, sign-in-handoff, and OAuth HTTP routes for the Marble server.

use super::{MarbleServer, RequestHead, Response, decode_path_segment};
use crate::accounts::{
    OAuthFlowRecord, default_profile_name, handoff_open, new_browser_profile, new_sign_in_handoff,
    normalize_origin,
};
use crate::state::ProductState;
use serde_json::{Value, json};
use std::path::PathBuf;

impl MarbleServer {
    pub(super) fn accounts_route(
        &self,
        head: &RequestHead,
        path: &str,
        body: &str,
    ) -> Option<Response> {
        if head.method == "GET" && path == "/api/browser/profiles" {
            return Some(self.browser_profiles_response());
        }
        if head.method == "POST" && path == "/api/browser/profiles" {
            return Some(self.create_browser_profile(body));
        }
        if head.method == "POST"
            && let Some(rest) = path.strip_prefix("/api/browser/profiles/")
            && let Some(id) = rest.strip_suffix("/delete")
        {
            return Some(self.delete_browser_profile(&decode_path_segment(id)));
        }
        if head.method == "GET" && path == "/api/sign-in-handoffs" {
            return Some(self.sign_in_handoffs_response(head));
        }
        if head.method == "POST" && path == "/api/sign-in-handoffs" {
            return Some(self.create_sign_in_handoff(body));
        }
        if head.method == "POST"
            && let Some(rest) = path.strip_prefix("/api/sign-in-handoffs/")
            && let Some((id, action)) = rest.rsplit_once('/')
        {
            let id = decode_path_segment(id);
            return Some(match action {
                "complete" => self.settle_sign_in_handoff(&id, "completed"),
                "cancel" => self.settle_sign_in_handoff(&id, "cancelled"),
                _ => Response::error(404, "not_found"),
            });
        }
        if head.method == "POST"
            && let Some(rest) = path.strip_prefix("/api/connectors/")
        {
            let parts: Vec<&str> = rest.split('/').collect();
            if let [id, "oauth", action] = parts.as_slice() {
                let id = decode_path_segment(id);
                return Some(match *action {
                    "start" => self.start_connector_oauth(&id, body),
                    "complete" => self.complete_connector_oauth(&id, body),
                    "cancel" => self.cancel_connector_oauth(&id, body),
                    _ => Response::error(404, "not_found"),
                });
            }
        }
        None
    }

    fn oauth_redirect_uri(&self, connector_kind: &str) -> String {
        let address = self.local_addr();
        let host = if address.ip().is_loopback() {
            address.ip().to_string()
        } else {
            "127.0.0.1".to_string()
        };
        let provider = crate::oauth::OAuthProvider::for_connector_kind(connector_kind)
            .map(|provider| provider.callback_slug())
            .unwrap_or("oauth");
        format!(
            "http://{host}:{}/api/oauth/callback/{provider}",
            address.port()
        )
    }

    fn desktop_frame_details(&self) -> (Option<String>, bool) {
        let Some(desktop) = &self.desktop else {
            return (None, false);
        };
        desktop.ensure_background();
        let status = desktop.api_status();
        let available = status["available"].as_bool().unwrap_or(false);
        let session = status["sessionId"]
            .as_str()
            .filter(|session| !session.is_empty())
            .map(str::to_owned);
        (session, available)
    }

    /// Open one URL in the persistent headed browser belonging to a Marble.
    /// The URL is never written to diagnostics or product state here; OAuth
    /// state and sign-in destinations are routing secrets while the person is
    /// using the page, even when they are not bearer tokens themselves.
    fn open_host_browser(&self, marble_id: &str, url: &str, oauth_connector: Option<&str>) {
        let Some(browser) = self.browser.clone() else {
            return;
        };
        let (profile, profiles_changed) = {
            let mut guard = self.lock_state();
            let changed = ensure_browser_profiles(&mut guard);
            if changed {
                guard.bump();
            }
            let profile = guard
                .browser_profiles
                .iter()
                .filter(|profile| profile.marble_id == marble_id)
                .max_by_key(|profile| {
                    (profile.last_used_at, profile.created_at, profile.id.clone())
                })
                .map(|profile| profile.path_safe_name.clone())
                .unwrap_or_else(|| crate::accounts::default_profile_name(marble_id));
            (profile, changed)
        };
        if profiles_changed {
            self.save_state();
        }
        let mut options = crate::browser::BrowserSessionOptions {
            profile: Some(profile),
            headed: true,
            ..Default::default()
        };
        if let Some(desktop) = &self.desktop {
            desktop.ensure_background();
            let status = desktop.api_status();
            options.display = status
                .get("displayId")
                .and_then(Value::as_str)
                .map(str::to_owned)
                .or_else(|| std::env::var("DISPLAY").ok());
            options.xauthority = status
                .get("xauthorityPath")
                .and_then(Value::as_str)
                .map(PathBuf::from)
                .or_else(|| std::env::var_os("XAUTHORITY").map(PathBuf::from));
        }
        let workspace = self
            .store
            .as_deref()
            .and_then(|store| store.data_dir().map(PathBuf::from))
            .unwrap_or_else(|| std::env::temp_dir().join("glass-marble-browser"))
            .join("host-browser");
        if std::fs::create_dir_all(&workspace).is_err() {
            return;
        }
        let state = std::sync::Arc::clone(&self.state);
        let store = self.store.clone();
        let events = self.events.clone();
        let connector_id = oauth_connector.map(str::to_owned);
        let url = url.to_owned();
        std::thread::spawn(move || {
            let result = browser.call_with_options(
                &workspace,
                "browser_navigate",
                json!({"url":url}),
                &[],
                &options,
            );
            let failed = match &result {
                Err(_) => true,
                Ok(value) => value["isError"] == true,
            };
            if !failed {
                return;
            }
            let snapshot = {
                let mut guard = state.lock().unwrap_or_else(|error| error.into_inner());
                if let Some(connector_id) = &connector_id
                    && let Some(connector) = guard
                        .connectors
                        .iter_mut()
                        .find(|connector| connector.id == *connector_id)
                {
                    connector.auth.message =
                        "The host browser could not open the sign-in page.".into();
                    connector.last_error = connector.auth.message.clone();
                    connector.updated_at = crate::worker::now_millis();
                }
                guard.bump();
                guard.clone()
            };
            crate::store::persist_optional(store.as_deref(), &snapshot);
            events.publish(
                "",
                "",
                "browser.launch_failed",
                json!({"message":"the host browser could not open the requested page"}),
            );
        });
    }

    fn browser_profiles_response(&self) -> Response {
        let (profiles, changed) = {
            let mut guard = self.lock_state();
            let changed = ensure_browser_profiles(&mut guard);
            if changed {
                guard.bump();
            }
            let mut profiles = guard.browser_profiles.clone();
            profiles.sort_by(|left, right| {
                (&left.marble_id, &left.name, &left.id).cmp(&(
                    &right.marble_id,
                    &right.name,
                    &right.id,
                ))
            });
            (profiles, changed)
        };
        if changed {
            self.save_state();
        }
        Response::json(200, json!({"profiles":profiles})).with_header("Cache-Control", "no-store")
    }

    fn create_browser_profile(&self, body: &str) -> Response {
        let parsed: Value = match serde_json::from_str(body) {
            Ok(value) => value,
            Err(_) => return Response::error(400, "invalid_json"),
        };
        let marble_id = parsed["marbleId"].as_str().unwrap_or_default().trim();
        let name = parsed["name"].as_str().unwrap_or_default().trim();
        let profile = {
            let mut guard = self.lock_state();
            if !Self::marble_exists(&guard, marble_id) {
                return Response::error(404, "unknown_marble");
            }
            if guard.browser_profiles.iter().any(|profile| {
                profile.marble_id == marble_id && profile.name.eq_ignore_ascii_case(name)
            }) {
                return Response::json(409, json!({"error":"browser_profile_exists"}));
            }
            let mut profile = match new_browser_profile(marble_id, name) {
                Ok(profile) => profile,
                Err(message) => {
                    return Response::json(
                        400,
                        json!({"error":"invalid_browser_profile","message":message}),
                    );
                }
            };
            profile.path_safe_name = unique_profile_path(&guard, &profile.path_safe_name);
            let Some(browser) = self.browser.as_ref() else {
                return Response::json(503, json!({"error":"browser_unavailable"}));
            };
            if let Err(error) = browser.manage_profile("create", &profile.path_safe_name) {
                return Response::json(
                    500,
                    json!({"error":"browser_profile_create_failed","message":error}),
                );
            }
            guard.browser_profiles.push(profile.clone());
            guard.bump();
            profile
        };
        self.save_state();
        self.events
            .publish("", "", "browserProfile.created", json!({"profile":profile}));
        Response::json(202, json!({"ok":true,"profile":profile}))
    }

    fn delete_browser_profile(&self, id: &str) -> Response {
        let profile = {
            let guard = self.lock_state();
            guard
                .browser_profiles
                .iter()
                .find(|profile| profile.id == id)
                .cloned()
        };
        let Some(profile) = profile else {
            return Response::error(404, "unknown_browser_profile");
        };
        {
            let guard = self.lock_state();
            let remaining = guard
                .browser_profiles
                .iter()
                .filter(|item| item.marble_id == profile.marble_id && item.id != id)
                .count();
            if remaining == 0 {
                return Response::json(
                    409,
                    json!({"error":"last_browser_profile","message":"each Marble keeps at least one persistent browser profile"}),
                );
            }
        }
        let Some(browser) = self.browser.as_ref() else {
            return Response::json(503, json!({"error":"browser_unavailable"}));
        };
        if let Err(error) = browser.manage_profile("delete", &profile.path_safe_name) {
            return Response::json(
                409,
                json!({"error":"browser_profile_delete_failed","message":error}),
            );
        }
        {
            let mut guard = self.lock_state();
            guard.browser_profiles.retain(|item| item.id != id);
            guard.bump();
        }
        self.save_state();
        self.events.publish(
            "",
            "",
            "browserProfile.deleted",
            json!({"profileId":id,"deleted":true}),
        );
        Response::json(200, json!({"ok":true,"deleted":true}))
    }

    fn sign_in_handoffs_response(&self, head: &RequestHead) -> Response {
        let status = head.query_param("status");
        let (handoffs, changed) = {
            let mut guard = self.lock_state();
            let changed = expire_sign_in_handoffs(&mut guard);
            if changed {
                guard.bump();
            }
            let handoffs = guard
                .sign_in_handoffs
                .iter()
                .filter(|handoff| {
                    status.as_deref().is_none_or(|wanted| {
                        if wanted == "active" {
                            handoff_open(&handoff.status)
                        } else {
                            handoff.status == wanted
                        }
                    })
                })
                .cloned()
                .collect::<Vec<_>>();
            (handoffs, changed)
        };
        if changed {
            self.save_state();
        }
        Response::json(200, json!({"handoffs":handoffs})).with_header("Cache-Control", "no-store")
    }

    fn create_sign_in_handoff(&self, body: &str) -> Response {
        let parsed: Value = match serde_json::from_str(body) {
            Ok(value) => value,
            Err(_) => return Response::error(400, "invalid_json"),
        };
        let marble_id = parsed["marbleId"].as_str().unwrap_or_default().trim();
        let profile_id = parsed["profileId"].as_str().unwrap_or_default().trim();
        let origin = match normalize_origin(parsed["origin"].as_str().unwrap_or_default()) {
            Ok(origin) => origin,
            Err(message) => {
                return Response::json(
                    400,
                    json!({"error":"invalid_sign_in_origin","message":message}),
                );
            }
        };
        let prompt = parsed["prompt"]
            .as_str()
            .unwrap_or_default()
            .chars()
            .take(1000)
            .collect::<String>();
        let (desktop_session, desktop_available) = self.desktop_frame_details();
        let handoff = {
            let mut guard = self.lock_state();
            if !Self::marble_exists(&guard, marble_id) {
                return Response::error(404, "unknown_marble");
            }
            let Some(profile) = guard
                .browser_profiles
                .iter_mut()
                .find(|profile| profile.id == profile_id)
            else {
                return Response::error(404, "unknown_browser_profile");
            };
            if profile.marble_id != marble_id {
                return Response::json(409, json!({"error":"browser_profile_marble_mismatch"}));
            }
            profile.last_used_at = crate::worker::now_millis();
            let mut handoff = new_sign_in_handoff(
                marble_id,
                profile_id,
                &origin,
                parsed["conversationId"]
                    .as_str()
                    .filter(|value| !value.is_empty()),
                parsed["taskId"].as_str().filter(|value| !value.is_empty()),
            );
            handoff.desktop_session_id = desktop_session;
            if desktop_available {
                handoff.status = "active".into();
            }
            let conversation = if handoff.conversation_id.is_empty() {
                action_conversation(&guard, marble_id)
            } else {
                handoff.conversation_id.clone()
            };
            handoff.conversation_id = conversation.clone();
            let title = format!("Sign in to {}", origin_host(&handoff.origin));
            let body = if prompt.trim().is_empty() {
                format!(
                    "Marble needs the signed-in browser session for {}. Use the inline browser frame; passwords and codes stay with you.",
                    handoff.origin
                )
            } else {
                prompt
            };
            guard.sign_in_handoffs.push(handoff.clone());
            guard.push_human_action(
                "signInHandoff",
                &title,
                &body,
                &conversation,
                &handoff.task_id,
                json!({
                    "signInHandoffId":handoff.id,
                    "profileId":handoff.profile_id,
                    "origin":handoff.origin,
                }),
            );
            guard.bump();
            handoff
        };
        self.save_state();
        self.events.publish(
            &handoff.conversation_id,
            &handoff.task_id,
            "signInHandoff.created",
            json!({"handoff":handoff}),
        );
        self.open_host_browser(&handoff.marble_id, &handoff.origin, None);
        Response::json(202, json!({"ok":true,"handoff":handoff}))
    }

    fn settle_sign_in_handoff(&self, id: &str, status: &str) -> Response {
        let outcome = {
            let mut guard = self.lock_state();
            expire_sign_in_handoffs(&mut guard);
            let Some(index) = guard
                .sign_in_handoffs
                .iter()
                .position(|handoff| handoff.id == id)
            else {
                return Response::error(404, "unknown_sign_in_handoff");
            };
            if !handoff_open(&guard.sign_in_handoffs[index].status) {
                return Response::json(
                    409,
                    json!({"error":"sign_in_handoff_closed","handoff":guard.sign_in_handoffs[index]}),
                );
            }
            let handoff = &mut guard.sign_in_handoffs[index];
            handoff.status = status.into();
            handoff.resolved_at = crate::worker::now_millis();
            let handoff = handoff.clone();
            guard.resolve_human_actions("signInHandoff", "signInHandoffId", id, status);
            guard.bump();
            handoff
        };
        self.save_state();
        self.events.publish(
            &outcome.conversation_id,
            &outcome.task_id,
            "signInHandoff.resolved",
            json!({"handoff":outcome}),
        );
        Response::json(200, json!({"ok":true,"handoff":outcome}))
    }

    fn start_connector_oauth(&self, id: &str, _body: &str) -> Response {
        let Some(connector) = self.connector_by_id(id) else {
            return Response::error(404, "unknown_connector");
        };
        if crate::oauth::OAuthProvider::for_connector_kind(&connector.kind).is_none() {
            return Response::json(400, json!({"error":"oauth_unsupported_connector"}));
        }
        let Some(store) = self.store.as_deref() else {
            return Response::json(503, json!({"error":"connector_storage_unavailable"}));
        };
        let redirect_uri = self.oauth_redirect_uri(&connector.kind);
        let (state, authorization_url, expires_at) = match crate::oauth::start_flow(
            store,
            &connector,
            &redirect_uri,
        ) {
            Ok(flow) => flow,
            Err(error) => {
                return Response::json(
                    503,
                    json!({"error":"oauth_unavailable","message":glass_redaction::redact_text(&error)}),
                );
            }
        };
        let flow_id = format!("oauth-{}", crate::next_request_id());
        let flow = {
            let mut guard = self.lock_state();
            let now = crate::worker::now_millis();
            let superseded = guard
                .oauth_flows
                .iter_mut()
                .filter(|flow| flow.connector_id == id && flow.status == "pending")
                .map(|flow| {
                    flow.status = "cancelled".into();
                    flow.resolved_at = now;
                    (flow.id.clone(), flow.state.clone())
                })
                .collect::<Vec<_>>();
            for (flow_id, flow_state) in superseded {
                crate::oauth::clear_pending_secret(store, &flow_state);
                guard.resolve_human_actions("connectorOAuth", "oauthId", &flow_id, "cancelled");
            }
            let flow = OAuthFlowRecord {
                id: flow_id.clone(),
                connector_id: connector.id.clone(),
                marble_id: connector.marble_id.clone(),
                provider: connector.kind.clone(),
                authorization_url,
                state,
                redirect_uri,
                status: "pending".into(),
                account: None,
                error: String::new(),
                created_at: now,
                expires_at,
                resolved_at: 0,
            };
            guard.oauth_flows.push(flow.clone());
            if let Some(stored) = guard
                .connectors
                .iter_mut()
                .find(|stored| stored.id == connector.id)
            {
                stored.auth.status = "pending".into();
                stored.auth.message = "Finish sign-in in the inline browser frame.".into();
                stored.updated_at = now;
            }
            let conversation = action_conversation(&guard, &connector.marble_id);
            guard.push_human_action(
                "connectorOAuth",
                &format!("Connect {}", connector.name),
                "Open the authorization page inline and approve access. The host stores tokens only in its encrypted vault.",
                &conversation,
                "",
                json!({
                    "oauthId":flow.id,
                    "connectorId":connector.id,
                    "provider":connector.kind,
                }),
            );
            guard.bump();
            flow
        };
        self.save_state();
        self.events.publish(
            "",
            "",
            "connector.oauth.started",
            json!({"oauthId":flow.id,"connectorId":connector.id}),
        );
        let mut response = flow.response();
        let (desktop_session, _) = self.desktop_frame_details();
        if let Some(display) = response.get_mut("display").and_then(Value::as_object_mut) {
            display.insert("desktopSessionId".into(), json!(desktop_session));
        }
        self.open_host_browser(
            &connector.marble_id,
            &flow.authorization_url,
            Some(&connector.id),
        );
        Response::json(202, response)
    }

    fn complete_connector_oauth(&self, id: &str, body: &str) -> Response {
        let parsed: Value = match serde_json::from_str(body) {
            Ok(value) => value,
            Err(_) => return Response::error(400, "invalid_json"),
        };
        let oauth_id = parsed["oauthId"].as_str().unwrap_or_default();
        if oauth_id.is_empty() {
            return Response::json(400, json!({"error":"oauth_id_required"}));
        }
        let Some(connector) = self.connector_by_id(id) else {
            return Response::error(404, "unknown_connector");
        };
        let Some(flow) = ({
            let guard = self.lock_state();
            guard
                .oauth_flows
                .iter()
                .find(|flow| flow.id == oauth_id && flow.connector_id == id)
                .cloned()
        }) else {
            return Response::error(404, "unknown_oauth_flow");
        };
        if flow.status != "pending" {
            return Response::json(409, json!({"error":"oauth_flow_closed"}));
        }
        if let Some(state) = parsed["state"].as_str().filter(|state| !state.is_empty())
            && state != flow.state
        {
            return Response::json(409, json!({"error":"oauth_state_mismatch"}));
        }
        let Some(store) = self.store.as_deref() else {
            return Response::json(503, json!({"error":"connector_storage_unavailable"}));
        };
        if let Some(error) = parsed["error"].as_str().filter(|error| !error.is_empty()) {
            return self.fail_connector_oauth(flow, &glass_redaction::redact_text(error));
        }
        let code = parsed["code"].as_str().unwrap_or_default().trim();
        if code.is_empty() || code.len() > 4096 || code.bytes().any(|byte| byte < 32) {
            return Response::json(400, json!({"error":"oauth_code_required"}));
        }
        match crate::oauth::complete_flow(store, &connector, &flow.state, code, &flow.redirect_uri)
        {
            Ok(account) => self.finish_connector_oauth(flow, account, None),
            Err(error) => self.finish_connector_oauth(
                flow,
                String::new(),
                Some(glass_redaction::redact_text(&error)),
            ),
        }
    }

    fn cancel_connector_oauth(&self, id: &str, body: &str) -> Response {
        let parsed: Value = match serde_json::from_str(body) {
            Ok(value) => value,
            Err(_) => return Response::error(400, "invalid_json"),
        };
        let oauth_id = parsed["oauthId"].as_str().unwrap_or_default();
        let Some(flow) = ({
            let guard = self.lock_state();
            guard
                .oauth_flows
                .iter()
                .find(|flow| flow.id == oauth_id && flow.connector_id == id)
                .cloned()
        }) else {
            return Response::error(404, "unknown_oauth_flow");
        };
        if flow.status != "pending" {
            return Response::json(409, json!({"error":"oauth_flow_closed"}));
        }
        if let Some(store) = self.store.as_deref() {
            crate::oauth::clear_pending_secret(store, &flow.state);
        }
        self.finish_connector_oauth(flow, String::new(), Some("cancelled".into()))
    }

    fn fail_connector_oauth(&self, flow: OAuthFlowRecord, error: &str) -> Response {
        if let Some(store) = self.store.as_deref() {
            crate::oauth::clear_pending_secret(store, &flow.state);
        }
        self.finish_connector_oauth(flow, String::new(), Some(error.to_string()))
    }

    fn finish_connector_oauth(
        &self,
        flow: OAuthFlowRecord,
        account: String,
        error: Option<String>,
    ) -> Response {
        let connector = {
            let mut guard = self.lock_state();
            let now = crate::worker::now_millis();
            let failed = error.as_deref().is_some_and(|error| error != "cancelled");
            let cancelled = error.as_deref() == Some("cancelled");
            let status = if error.is_none() {
                "completed"
            } else if cancelled {
                "cancelled"
            } else {
                "failed"
            };
            if let Some(stored_flow) = guard
                .oauth_flows
                .iter_mut()
                .find(|stored| stored.id == flow.id)
            {
                stored_flow.status = status.into();
                stored_flow.account = (!account.is_empty()).then_some(account.clone());
                stored_flow.error = if failed {
                    error.clone().unwrap_or_default()
                } else {
                    String::new()
                };
                stored_flow.resolved_at = now;
            }
            if let Some(connector) = guard
                .connectors
                .iter_mut()
                .find(|connector| connector.id == flow.connector_id)
            {
                if error.is_none() {
                    connector.transport = crate::oauth::default_transport();
                    connector.url = None;
                    connector.auth.status = "connected".into();
                    connector.auth.account = (!account.is_empty()).then_some(account.clone());
                    connector.auth.message.clear();
                    connector.last_error.clear();
                    connector.tools = crate::oauth::tool_definitions(&connector.kind);
                    connector.last_sync_at = Some(now);
                } else {
                    connector.auth.status = if cancelled { "required" } else { "error" }.into();
                    connector.auth.message = if cancelled {
                        "Sign-in was cancelled.".into()
                    } else {
                        error
                            .clone()
                            .unwrap_or_default()
                            .chars()
                            .take(500)
                            .collect()
                    };
                    connector.last_error = connector.auth.message.clone();
                }
                connector.updated_at = now;
            }
            guard.resolve_human_actions("connectorOAuth", "oauthId", &flow.id, status);
            guard.bump();
            guard
                .connectors
                .iter()
                .find(|connector| connector.id == flow.connector_id)
                .cloned()
        };
        self.save_state();
        let Some(connector) = connector else {
            return Response::error(404, "unknown_connector");
        };
        self.events.publish(
            "",
            "",
            "connector.oauth.resolved",
            json!({"connector":connector,"oauthId":flow.id}),
        );
        if let Some(error) = error.filter(|error| error != "cancelled") {
            Response::json(
                502,
                json!({"ok":false,"error":"oauth_failed","message":error,"connector":connector}),
            )
        } else {
            Response::json(200, json!({"ok":true,"connector":connector}))
        }
    }

    /// Expire provider flows whose owner never finished sign-in. This is a
    /// lazy maintenance sweep rather than a provider callback: the PKCE
    /// verifier leaves the vault, the connector becomes connectable again,
    /// and the inline human action stops counting as pending.
    pub(super) fn expire_connector_oauth_flows(&self) -> bool {
        let now = crate::worker::now_millis();
        let (expired, connectors) = {
            let mut guard = self.lock_state();
            let expired = guard
                .oauth_flows
                .iter()
                .filter(|flow| flow.status == "pending" && flow.expires_at <= now)
                .map(|flow| {
                    (
                        flow.id.clone(),
                        flow.state.clone(),
                        flow.connector_id.clone(),
                    )
                })
                .collect::<Vec<_>>();
            if expired.is_empty() {
                return false;
            }
            for flow in guard
                .oauth_flows
                .iter_mut()
                .filter(|flow| expired.iter().any(|(id, _, _)| id == &flow.id))
            {
                flow.status = "expired".into();
                flow.resolved_at = now;
                flow.error = "sign-in expired".into();
            }
            for (flow_id, _, connector_id) in &expired {
                if let Some(connector) = guard
                    .connectors
                    .iter_mut()
                    .find(|connector| connector.id == *connector_id)
                    .filter(|connector| connector.auth.status == "pending")
                {
                    connector.auth.status = "required".into();
                    connector.auth.message = "Sign-in expired. Start it again.".into();
                    connector.updated_at = now;
                }
                guard.resolve_human_actions("connectorOAuth", "oauthId", flow_id, "expired");
            }
            guard.bump();
            let connectors = expired
                .iter()
                .filter_map(|(flow_id, _, connector_id)| {
                    guard
                        .connectors
                        .iter()
                        .find(|connector| connector.id == *connector_id)
                        .cloned()
                        .map(|connector| (flow_id.clone(), connector))
                })
                .collect::<Vec<_>>();
            (expired, connectors)
        };
        if let Some(store) = self.store.as_deref() {
            for (_, flow_state, _) in &expired {
                crate::oauth::clear_pending_secret(store, flow_state);
            }
        }
        self.save_state();
        for (flow_id, connector) in &connectors {
            self.events.publish(
                "",
                "",
                "connector.oauth.resolved",
                json!({"connector":connector,"oauthId":flow_id}),
            );
        }
        true
    }

    pub(super) fn oauth_callback(&self, head: &RequestHead) -> Response {
        self.expire_connector_oauth_flows();
        let state = head.query_param("state").unwrap_or_default();
        let code = head.query_param("code");
        let provider_error = head.query_param("error");
        let Some(flow) = ({
            let guard = self.lock_state();
            guard
                .oauth_flows
                .iter()
                .find(|flow| flow.status == "pending" && flow.state == state)
                .cloned()
        }) else {
            return oauth_html(
                "Marble sign-in expired",
                "This authorization flow is no longer pending. Return to Marble and start it again.",
            );
        };
        if flow.expires_at <= crate::worker::now_millis() {
            return oauth_html(
                "Marble sign-in expired",
                "This authorization flow expired. Return to Marble and start it again.",
            );
        }
        if let Some(error) = provider_error.filter(|error| !error.is_empty()) {
            let _ = self.fail_connector_oauth(flow, &glass_redaction::redact_text(&error));
            return oauth_html(
                "Marble sign-in did not finish",
                "The provider returned an error. Return to Marble to retry.",
            );
        }
        let Some(code) = code.filter(|code| !code.is_empty() && code.len() <= 4096) else {
            return oauth_html(
                "Marble sign-in did not finish",
                "The provider did not return an authorization code. Return to Marble to retry.",
            );
        };
        let Some(connector) = self.connector_by_id(&flow.connector_id) else {
            return oauth_html(
                "Marble connector missing",
                "The connector was removed before sign-in completed.",
            );
        };
        let Some(store) = self.store.as_deref() else {
            return oauth_html(
                "Marble storage unavailable",
                "The host could not reach connector storage.",
            );
        };
        match crate::oauth::complete_flow(store, &connector, &flow.state, &code, &flow.redirect_uri)
        {
            Ok(account) => {
                let _ = self.finish_connector_oauth(flow, account, None);
                oauth_html(
                    "Marble connector connected",
                    "You can close this page and return to Marble.",
                )
            }
            Err(error) => {
                let _ = self.finish_connector_oauth(
                    flow,
                    String::new(),
                    Some(glass_redaction::redact_text(&error)),
                );
                oauth_html(
                    "Marble sign-in did not finish",
                    "The authorization code could not be exchanged. Return to Marble to retry.",
                )
            }
        }
    }
}

fn ensure_browser_profiles(state: &mut ProductState) -> bool {
    let mut marble_ids = vec!["marble".to_string()];
    marble_ids.extend(state.prism.marbles.iter().map(|marble| marble.id.clone()));
    marble_ids.sort();
    marble_ids.dedup();
    let mut changed = false;
    for marble_id in marble_ids {
        if state
            .browser_profiles
            .iter()
            .any(|profile| profile.marble_id == marble_id)
        {
            continue;
        }
        let name = default_profile_name(&marble_id);
        if let Ok(mut profile) = new_browser_profile(&marble_id, &name) {
            profile.path_safe_name = unique_profile_path(state, &profile.path_safe_name);
            state.browser_profiles.push(profile);
            changed = true;
        }
    }
    changed
}

fn unique_profile_path(state: &ProductState, base: &str) -> String {
    let mut candidate = base.to_string();
    let mut suffix = 2;
    while state
        .browser_profiles
        .iter()
        .any(|profile| profile.path_safe_name == candidate)
    {
        let tail = format!("-{suffix}");
        let keep = 64usize.saturating_sub(tail.len());
        candidate = format!("{}{tail}", base.chars().take(keep).collect::<String>());
        suffix += 1;
    }
    candidate
}

fn expire_sign_in_handoffs(state: &mut ProductState) -> bool {
    let now = crate::worker::now_millis();
    let expired = state
        .sign_in_handoffs
        .iter()
        .filter(|handoff| handoff_open(&handoff.status) && handoff.expires_at <= now)
        .map(|handoff| handoff.id.clone())
        .collect::<Vec<_>>();
    if expired.is_empty() {
        return false;
    }
    for handoff in &mut state.sign_in_handoffs {
        if expired.iter().any(|id| id == &handoff.id) {
            handoff.status = "expired".into();
            handoff.resolved_at = now;
        }
    }
    for id in expired {
        state.resolve_human_actions("signInHandoff", "signInHandoffId", &id, "expired");
    }
    true
}

fn action_conversation(state: &ProductState, marble_id: &str) -> String {
    state
        .prism
        .get(marble_id)
        .map(|marble| marble.conversation_id.clone())
        .filter(|conversation| !conversation.is_empty())
        .or_else(|| {
            state
                .conversations
                .iter()
                .find(|conversation| !conversation.archived)
                .map(|conversation| conversation.id.clone())
        })
        .unwrap_or_default()
}

fn origin_host(origin: &str) -> String {
    url::Url::parse(origin)
        .ok()
        .and_then(|url| url.host_str().map(str::to_owned))
        .unwrap_or_else(|| origin.to_string())
}

fn oauth_html(title: &str, body: &str) -> Response {
    Response::html(format!(
        "<!doctype html><html><head><meta charset=\"utf-8\"><title>{}</title><style>body{{font-family:system-ui;margin:3rem;line-height:1.4}}main{{max-width:34rem}}</style></head><body><main><h1>{}</h1><p>{}</p></main></body></html>",
        html_escape(title),
        html_escape(title),
        html_escape(body)
    ))
}

fn html_escape(text: &str) -> String {
    text.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
        .replace('\'', "&#39;")
}
