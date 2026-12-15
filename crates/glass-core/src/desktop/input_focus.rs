//! Focused-editable detection for realtime owner keyboard input.
//!
//! The watcher listens to the managed session's private AT-SPI bus and keeps
//! only bounded focus metadata. It never reads or stores the field's value.

use std::collections::{HashSet, VecDeque};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use atspi::events::event_wrappers::ObjectEvents;
use atspi::events::{DBusMatchRule, RegistryEventString};
use atspi::events::{Event, object::StateChangedEvent};
use atspi::proxy::accessible::{AccessibleProxy, ObjectRefExt};
use atspi::{Interface, State};
use futures_lite::stream::StreamExt;
use serde_json::{Value, json};

use super::Desktop;

const WATCHER_RETRY_DELAY: Duration = Duration::from_secs(2);
const ATSPI_CONNECT_TIMEOUT: Duration = Duration::from_secs(2);
const ATSPI_CALL_TIMEOUT: Duration = Duration::from_millis(500);
const INITIAL_SCAN_BUDGET: Duration = Duration::from_secs(2);
const INITIAL_SCAN_MAX_NODES: usize = 512;
const INITIAL_SCAN_MAX_DEPTH: usize = 14;
const MAX_ROLE_CHARS: usize = 64;

#[derive(Default)]
pub(super) struct InputFocusState {
    session_id: String,
    editable: bool,
    protected: bool,
    role: String,
    sequence: u64,
}

impl InputFocusState {
    fn reset(&mut self, session_id: &str) {
        if self.session_id != session_id {
            self.session_id = session_id.to_owned();
            self.editable = false;
            self.protected = false;
            self.role.clear();
            self.sequence = 0;
        }
    }

    fn publish(&mut self, session_id: &str, update: FocusedControl) {
        if self.session_id != session_id {
            return;
        }
        self.editable = update.editable;
        self.protected = update.protected;
        self.role = update.role;
        self.sequence = self.sequence.saturating_add(1);
    }

    fn clear(&mut self, session_id: &str) {
        if self.session_id != session_id {
            return;
        }
        self.editable = false;
        self.protected = false;
        self.role.clear();
        self.sequence = self.sequence.saturating_add(1);
    }

    fn json(&self, session_id: &str) -> Value {
        let current = self.session_id == session_id;
        json!({
            "sessionId": session_id,
            "editable": current && self.editable,
            "protected": current && self.protected,
            "role": if current { self.role.as_str() } else { "" },
            "sequence": if current { self.sequence } else { 0 },
        })
    }
}

#[derive(Default)]
pub(super) struct InputFocusWatcherState {
    session_id: Option<String>,
    retry_after: Option<(String, Instant)>,
    generation: u64,
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct FocusedControl {
    editable: bool,
    protected: bool,
    role: String,
}

fn bounded_role(role: &str) -> String {
    role.chars().take(MAX_ROLE_CHARS).collect()
}

fn focused_control(
    enabled: bool,
    editable_interface: bool,
    editable_state: bool,
    read_only: bool,
    role: &str,
) -> FocusedControl {
    let protected = role.to_ascii_lowercase().contains("password");
    FocusedControl {
        editable: enabled && (editable_interface || editable_state) && !read_only,
        protected: enabled && protected,
        role: if enabled {
            bounded_role(role)
        } else {
            String::new()
        },
    }
}

struct FocusedStateChangedSubscription;

impl RegistryEventString for FocusedStateChangedSubscription {
    const REGISTRY_EVENT_STRING: &'static str = "object:state-changed:focused";
}

impl DBusMatchRule for FocusedStateChangedSubscription {
    const MATCH_RULE_STRING: &'static str = <StateChangedEvent as DBusMatchRule>::MATCH_RULE_STRING;
}

type SharedFocus = Arc<Mutex<InputFocusState>>;
type SharedWatcher = Arc<Mutex<InputFocusWatcherState>>;

pub(super) fn shared_focus() -> SharedFocus {
    Arc::new(Mutex::new(InputFocusState::default()))
}

pub(super) fn shared_watcher() -> SharedWatcher {
    Arc::new(Mutex::new(InputFocusWatcherState::default()))
}

/// Retire one watcher generation. A replacement watcher for the same desktop
/// session can already be running when the older thread unwinds, so stale
/// cleanup must neither clear the replacement's focus state nor make the
/// supervisor forget that a current watcher exists.
fn finish_input_focus_watcher(
    session_id: &str,
    generation: u64,
    focus: &SharedFocus,
    watcher_state: &SharedWatcher,
) {
    let mut focus_state = focus.lock().unwrap_or_else(|error| error.into_inner());
    let mut watcher = watcher_state
        .lock()
        .unwrap_or_else(|error| error.into_inner());
    if watcher.session_id.as_deref() == Some(session_id) && watcher.generation == generation {
        focus_state.clear(session_id);
        watcher.session_id = None;
        watcher.retry_after = Some((session_id.to_owned(), Instant::now() + WATCHER_RETRY_DELAY));
    }
}

impl Desktop {
    /// Return the current focused-editable state, starting the private AT-SPI
    /// listener lazily. The socket callers poll this cheap state; the D-Bus
    /// work stays on the watcher thread instead of in the input path.
    pub(super) fn input_focus_for_session(
        &self,
        expected_session_id: &str,
    ) -> Result<Value, String> {
        if self
            .session
            .lock()
            .map_err(|_| "Desktop state unavailable")?
            .is_none()
        {
            self.restore_reusable_session()?;
        }
        let (session_id, address) = {
            let guard = self
                .session
                .lock()
                .map_err(|_| "Desktop state unavailable")?;
            let session = guard
                .as_ref()
                .ok_or("No managed desktop session is running")?;
            if session.id != expected_session_id {
                return Err(
                    "The managed desktop session changed; call desktop_status and retry".into(),
                );
            }
            let address = std::fs::read_to_string(session.directory.join("atspi-bus.address"))
                .map_err(|_| "Managed desktop AT-SPI bus address is unavailable".to_owned())?;
            (session.id.clone(), address.trim().to_owned())
        };
        if address.is_empty()
            || address.len() > 4096
            || !address.starts_with("unix:")
            || address.contains(['\n', '\r'])
        {
            return Err("Managed desktop AT-SPI bus address is invalid".into());
        }
        self.ensure_input_focus_watcher(&session_id, &address);
        let state = self
            .input_focus
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        Ok(state.json(&session_id))
    }

    fn ensure_input_focus_watcher(&self, session_id: &str, address: &str) {
        {
            let mut state = self
                .input_focus
                .lock()
                .unwrap_or_else(|error| error.into_inner());
            state.reset(session_id);
        }
        let mut watcher = self
            .input_focus_watcher
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        if watcher.session_id.as_deref() == Some(session_id)
            || watcher
                .retry_after
                .as_ref()
                .is_some_and(|(retry_session, retry_after)| {
                    retry_session == session_id && *retry_after > Instant::now()
                })
        {
            return;
        }
        watcher.session_id = Some(session_id.to_owned());
        watcher.retry_after = None;
        watcher.generation = watcher.generation.saturating_add(1);
        let generation = watcher.generation;
        let session_id_owned = session_id.to_owned();
        let retry_session_id = session_id.to_owned();
        let address_owned = address.to_owned();
        let focus = self.input_focus.clone();
        let watcher_state = self.input_focus_watcher.clone();
        let spawn = std::thread::Builder::new()
            .name(format!("desktop-input-focus-{session_id}"))
            .spawn(move || {
                if let Ok(runtime) = tokio::runtime::Builder::new_current_thread()
                    .enable_io()
                    .enable_time()
                    .build()
                {
                    let _ = runtime.block_on(watch_focus_events(
                        &session_id_owned,
                        &address_owned,
                        focus.clone(),
                    ));
                }
                finish_input_focus_watcher(&session_id_owned, generation, &focus, &watcher_state);
            });
        if spawn.is_err() {
            watcher.session_id = None;
            watcher.retry_after = Some((retry_session_id, Instant::now() + WATCHER_RETRY_DELAY));
        }
    }
}

async fn watch_focus_events(
    session_id: &str,
    address: &str,
    focus: SharedFocus,
) -> Result<(), String> {
    let address = address
        .parse()
        .map_err(|error| format!("Managed desktop AT-SPI bus address is invalid: {error}"))?;
    let connection = tokio::time::timeout(
        ATSPI_CONNECT_TIMEOUT,
        atspi::AccessibilityConnection::from_address(address),
    )
    .await
    .map_err(|_| "Timed out connecting to the managed desktop AT-SPI bus".to_owned())?
    .map_err(|error| format!("Could not connect to the managed desktop AT-SPI bus: {error}"))?;
    tokio::time::timeout(
        ATSPI_CONNECT_TIMEOUT,
        connection.register_event::<FocusedStateChangedSubscription>(),
    )
    .await
    .map_err(|_| "Timed out subscribing to desktop focus events".to_owned())?
    .map_err(|error| format!("Could not subscribe to desktop focus events: {error}"))?;
    // Create the broadcast receiver before the initial tree scan. A focus
    // transition during that bounded scan then remains queued behind the scan
    // result instead of falling into the gap before streaming starts.
    let mut events = Box::pin(connection.event_stream());
    if let Some(update) = scan_focused_control(&connection).await {
        focus
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .publish(session_id, update);
    }
    while let Some(event) = events.next().await {
        // zbus uses stream errors for transport/dispatch failure rather than a
        // ordinary recoverable focus transition. Retrying the whole watcher is
        // bounded; continuing here could spin forever on a permanently broken stream.
        let Ok(event) = event else {
            break;
        };
        let Event::Object(ObjectEvents::StateChanged(changed)) = event else {
            continue;
        };
        if changed.state != State::Focused {
            continue;
        }
        let update = inspect_focused_control(&connection, &changed).await;
        focus
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .publish(session_id, update);
    }
    Err("Managed desktop AT-SPI event stream ended".into())
}

/// Read the already-focused control once after subscribing. Focus events
/// report later transitions, but a realtime viewer often attaches after the
/// agent has already placed the caret in a sign-in field. The scan carries no
/// accessible names or values, only the same bounded editability metadata as
/// an event. It is hard-bounded because accessibility trees can be large or
/// contain unresponsive applications.
async fn scan_focused_control(
    connection: &atspi::AccessibilityConnection,
) -> Option<FocusedControl> {
    let root = AccessibleProxy::builder(connection.connection())
        .destination("org.a11y.atspi.Registry")
        .ok()?
        .build()
        .await
        .ok()?;
    let children = tokio::time::timeout(ATSPI_CALL_TIMEOUT, root.get_children())
        .await
        .ok()?
        .ok()?;
    let started = Instant::now();
    let mut pending: VecDeque<_> = children
        .into_iter()
        .map(|object| (object, 0usize))
        .collect();
    let mut seen = HashSet::new();
    let mut visited = 0usize;
    while let Some((object, depth)) = pending.pop_front() {
        if visited >= INITIAL_SCAN_MAX_NODES || started.elapsed() >= INITIAL_SCAN_BUDGET {
            break;
        }
        if !seen.insert(object.clone()) {
            continue;
        }
        visited += 1;
        let Ok(accessible) = object.as_accessible_proxy(connection.connection()).await else {
            continue;
        };
        let inspected = tokio::time::timeout(ATSPI_CALL_TIMEOUT, async {
            tokio::join!(
                accessible.get_interfaces(),
                accessible.get_state(),
                accessible.get_role_name(),
                accessible.get_children(),
            )
        })
        .await;
        let Ok((interfaces, states, role, children)) = inspected else {
            continue;
        };
        let states = states.unwrap_or_else(|_| atspi::StateSet::empty());
        if states.contains(State::Focused) {
            let editable_state = states.contains(State::Editable);
            let read_only = states.contains(State::ReadOnly);
            return Some(focused_control(
                true,
                interfaces
                    .map(|interfaces| interfaces.contains(Interface::EditableText))
                    .unwrap_or(false),
                editable_state,
                read_only,
                role.as_deref().unwrap_or_default(),
            ));
        }
        if depth < INITIAL_SCAN_MAX_DEPTH
            && started.elapsed() < INITIAL_SCAN_BUDGET
            && let Ok(children) = children
        {
            pending.extend(children.into_iter().map(|child| (child, depth + 1)));
        }
    }
    None
}

async fn inspect_focused_control(
    connection: &atspi::AccessibilityConnection,
    changed: &StateChangedEvent,
) -> FocusedControl {
    let Ok(accessible) = changed
        .item
        .as_accessible_proxy(connection.connection())
        .await
    else {
        return focused_control(changed.enabled, false, false, true, "");
    };
    let inspected = tokio::time::timeout(ATSPI_CALL_TIMEOUT, async {
        tokio::join!(
            accessible.get_interfaces(),
            accessible.get_state(),
            accessible.get_role_name(),
        )
    })
    .await;
    let Ok((interfaces, states, role)) = inspected else {
        return focused_control(changed.enabled, false, false, true, "");
    };
    let (editable_state, read_only) = states
        .map(|states| {
            (
                states.contains(State::Editable),
                states.contains(State::ReadOnly),
            )
        })
        .unwrap_or((false, true));
    focused_control(
        changed.enabled,
        interfaces
            .map(|interfaces| interfaces.contains(Interface::EditableText))
            .unwrap_or(false),
        editable_state,
        read_only,
        role.as_deref().unwrap_or_default(),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn focused_control_requires_enabled_editable_and_writable_state() {
        assert!(
            focused_control(true, true, false, false, "text").editable,
            "an editable text interface must open the owner keyboard"
        );
        assert!(
            focused_control(true, false, true, false, "terminal").editable,
            "the editable state covers terminal-like controls without EditableText"
        );
        for (enabled, editable_interface, editable_state, read_only) in [
            (false, true, true, false),
            (true, false, false, false),
            (true, true, true, true),
        ] {
            assert!(
                !focused_control(
                    enabled,
                    editable_interface,
                    editable_state,
                    read_only,
                    "text"
                )
                .editable
            );
        }
    }

    #[test]
    fn password_focus_is_editable_but_marked_protected() {
        let focus = focused_control(true, true, false, false, "password text");
        assert!(focus.editable);
        assert!(focus.protected);
    }

    #[test]
    fn stale_focus_state_is_not_reported_for_a_replaced_session() {
        let mut state = InputFocusState::default();
        state.reset("session-a");
        state.publish(
            "session-a",
            FocusedControl {
                editable: true,
                protected: false,
                role: "text".into(),
            },
        );
        assert_eq!(state.json("session-a")["editable"], true);
        assert_eq!(state.json("session-b")["editable"], false);
        assert_eq!(state.json("session-b")["sequence"], 0);
    }

    #[test]
    fn stale_watcher_cleanup_cannot_retire_a_replacement_generation() {
        let focus = shared_focus();
        focus.lock().unwrap().reset("session-a");
        focus.lock().unwrap().publish(
            "session-a",
            FocusedControl {
                editable: true,
                protected: false,
                role: "text".into(),
            },
        );
        let watcher = shared_watcher();
        {
            let mut state = watcher.lock().unwrap();
            state.session_id = Some("session-a".into());
            state.generation = 2;
        }

        finish_input_focus_watcher("session-a", 1, &focus, &watcher);
        assert_eq!(
            watcher.lock().unwrap().session_id.as_deref(),
            Some("session-a"),
            "stale cleanup must not hide the running replacement watcher"
        );
        assert_eq!(
            focus.lock().unwrap().json("session-a")["editable"],
            true,
            "stale cleanup must not erase the replacement generation's focus"
        );

        finish_input_focus_watcher("session-a", 2, &focus, &watcher);
        assert_eq!(watcher.lock().unwrap().session_id, None);
        assert!(watcher.lock().unwrap().retry_after.is_some());
        assert_eq!(focus.lock().unwrap().json("session-a")["editable"], false);
    }
}
