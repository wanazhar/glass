//! Shared settlement for browser-based owner handoffs that cannot launch.

use crate::accounts::fail_browser_launch_records;
use crate::events::EventBus;
use crate::state::ProductState;
use crate::store::StateStore;
use serde_json::json;
use std::sync::{Arc, Mutex};

/// Resolve the durable OAuth or sign-in handoff attached to a browser launch
/// that failed. Raw browser errors are deliberately not copied here: Chromium
/// diagnostics can repeat the authorization URL, whose OAuth state must not
/// become another transcript or diagnostic copy.
pub(crate) fn resolve_browser_launch_failure(
    state: &Arc<Mutex<ProductState>>,
    store: Option<&StateStore>,
    events: &EventBus,
    oauth_flow_id: Option<&str>,
    sign_in_handoff_id: Option<&str>,
) {
    let (snapshot, failure) = {
        let mut guard = state.lock().unwrap_or_else(|error| error.into_inner());
        let failure = fail_browser_launch_records(
            &mut guard,
            oauth_flow_id,
            sign_in_handoff_id,
            crate::worker::now_millis(),
        );
        (guard.clone(), failure)
    };
    if let (Some(store), Some((flow_state, _))) = (store, failure.oauth.as_ref()) {
        crate::oauth::clear_pending_secret(store, flow_state);
    }
    crate::store::persist_optional(store, &snapshot);
    if let (Some(flow_id), Some((_, connector))) = (oauth_flow_id, failure.oauth) {
        events.publish(
            "",
            "",
            "connector.oauth.resolved",
            json!({"connector":connector,"oauthId":flow_id}),
        );
    }
    if let Some(handoff) = failure.handoff {
        events.publish(
            &handoff.conversation_id,
            &handoff.task_id,
            "signInHandoff.resolved",
            json!({"handoff":handoff}),
        );
    }
    events.publish(
        "",
        "",
        "browser.launch_failed",
        json!({"message":"the host browser could not open the requested page"}),
    );
}
