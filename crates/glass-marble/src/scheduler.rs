//! The clock behind always-on: routines fire here.
//!
//! The scheduler is a single thread that wakes on a fixed tick, asks the
//! durable routine document what is due, and admits each due routine through
//! the same turn queue and pause queue a typed message uses. A firing joins the
//! routine lane, so it waits behind the messages a person typed and presence can
//! explain the wait. Nothing about an unattended run takes a shortcut around the
//! control layer.

use crate::events::EventBus;
use crate::notify::{self, Notification};
use crate::state::{ProductState, TaskRecord};
use crate::store::{self, StateStore};
use crate::worker::{TurnCommand, TurnRequest, TurnSender, now_millis};
use serde_json::json;
use std::sync::{Arc, Mutex, mpsc};
use std::time::Duration;

/// How often the scheduler looks for due routines.
pub const TICK: Duration = Duration::from_secs(20);
/// Persist the heartbeat every this many ticks even when nothing fired.
const HEARTBEAT_TICKS: u64 = 15;

fn lock(state: &Mutex<ProductState>) -> std::sync::MutexGuard<'_, ProductState> {
    state.lock().unwrap_or_else(|error| error.into_inner())
}

/// Start the routine scheduler. The thread lives as long as the process.
pub fn spawn_scheduler(
    state: Arc<Mutex<ProductState>>,
    store: Option<Arc<StateStore>>,
    events: EventBus,
    turn_tx: TurnSender,
    tick: Duration,
    browser: Option<Arc<crate::browser::BrowserPool>>,
) {
    let spawned = std::thread::Builder::new()
        .name("glass-marble-routines".into())
        .spawn(move || {
            let mut ticks = 0u64;
            loop {
                std::thread::sleep(tick);
                ticks = ticks.wrapping_add(1);
                run_tick_with_browser(
                    &state,
                    store.as_deref(),
                    &events,
                    &turn_tx,
                    now_millis(),
                    ticks.is_multiple_of(HEARTBEAT_TICKS),
                    browser.as_deref(),
                );
            }
        });
    if let Err(error) = spawned {
        tracing::warn!(%error, "could not start the routine scheduler");
    }
}

/// One scheduler wake-up: admit every due routine and persist the result.
/// Returns how many routines were admitted as turns.
pub fn run_tick(
    state: &Arc<Mutex<ProductState>>,
    store: Option<&StateStore>,
    events: &EventBus,
    turn_tx: &TurnSender,
    now: u64,
    persist_heartbeat: bool,
) -> usize {
    run_tick_with_browser(state, store, events, turn_tx, now, persist_heartbeat, None)
}

fn run_tick_with_browser(
    state: &Arc<Mutex<ProductState>>,
    store: Option<&StateStore>,
    events: &EventBus,
    turn_tx: &TurnSender,
    now: u64,
    persist_heartbeat: bool,
    browser: Option<&crate::browser::BrowserPool>,
) -> usize {
    let mut fired = 0usize;
    let mut notifications = Vec::new();
    let (snapshot, removed_workspaces) = {
        let mut guard = lock(state);
        guard.presence.beat();
        for expired in guard.routines.expire_due(now) {
            events.publish(
                "",
                "",
                "routine.expired",
                serde_json::to_value(&expired).unwrap_or(json!(null)),
            );
        }
        // A quiet window belongs to the schedule, not to notifications: a routine
        // that would run at 03:00 waits, and the gap is counted so catch-up runs
        // it once when the person is awake instead of replaying every occurrence.
        // Host maintenance that belongs to the night itself is exempt and is
        // admitted through the same queue and control layer as everything else.
        let quiet = guard.routines.quiet_now(now);
        let due = guard.routines.due_within(now, quiet);
        // The heartbeat tick is where a months-long instance folds its document
        // back inside the retention bounds.
        let before = if persist_heartbeat && browser.is_some() {
            guard
                .conversations
                .iter()
                .map(|record| {
                    let workspace = store
                        .and_then(|store| store.conversation_root(&record.id))
                        .map(|root| root.join("workspace"))
                        .and_then(|path| path.canonicalize().ok());
                    (record.id.clone(), workspace)
                })
                .collect::<Vec<_>>()
        } else {
            Vec::new()
        };
        let pruned = if persist_heartbeat {
            guard.prune(now)
        } else {
            crate::state::PruneSummary::default()
        };
        if due.is_empty() && !persist_heartbeat {
            return 0;
        }
        if !pruned.is_empty() {
            events.publish(
                "",
                "",
                "retention",
                json!({
                    "transcript": pruned.transcript,
                    "tasks": pruned.tasks,
                    "conversations": pruned.conversations,
                    "revision": guard.revision,
                }),
            );
        }
        let removed_workspaces = before
            .into_iter()
            .filter(|(id, _)| !guard.conversations.iter().any(|record| &record.id == id))
            .filter_map(|(_, workspace)| workspace)
            .collect::<Vec<_>>();
        for routine in due {
            if guard.control.paused {
                match guard.control.enqueue_routine(
                    routine.id.clone(),
                    routine.marble_id.clone(),
                    routine.conversation_id.clone(),
                    routine.prompt.clone(),
                    false,
                    false,
                ) {
                    Ok(entry) => {
                        guard.routines.note_run(&routine.id, "", now);
                        guard.routines.note_status(&routine.id, "queued");
                        let routine_event = events.publish(
                            "",
                            "",
                            "routine",
                            json!({
                                "routineId": routine.id,
                                "title": routine.title,
                                "queued": true,
                                "queueId": entry.id,
                                "missed": routine.missed_last_gap,
                            }),
                        );
                        notifications.push(
                            Notification::new(
                                "routine",
                                format!("{} is waiting", routine.title),
                                format!(
                                    "Marble is paused, so this routine joined the queue: {}",
                                    routine.prompt
                                ),
                                routine.conversation_id.as_deref().unwrap_or_default(),
                                "",
                            )
                            .with_source_event(routine_event.sequence),
                        );
                    }
                    Err(reason) => {
                        tracing::warn!(routine = %routine.id, %reason, "routine could not be queued");
                    }
                }
                continue;
            }
            let mut request =
                TurnRequest::new(routine.conversation_id.clone(), routine.prompt.clone());
            request.marble_id = Some(routine.marble_id.clone());
            request.routine_id = Some(routine.id.clone());
            // A firing that has not started yet is a durable `queued` row, like a
            // typed message waiting its turn, so presence can report it and a
            // restart does not lose sight of it. The worker replaces the row with
            // the real task when the engine admits the turn.
            let queued_id = request.host_task_id();
            guard.upsert_task(TaskRecord {
                marble_id: routine.marble_id.clone(),
                id: queued_id.clone(),
                conversation_id: routine.conversation_id.clone().unwrap_or_default(),
                status: "queued".into(),
                owner: "agent".into(),
                prompt: routine.prompt.clone(),
                at: now,
                routine_id: routine.id.clone(),
            });
            if turn_tx
                .send(TurnCommand {
                    request,
                    accepted: mpsc::channel().0,
                })
                .is_ok()
            {
                // The worker records the run when the durable task id exists, so
                // one firing is never counted twice.
                events.publish(
                    "",
                    "",
                    "routine.started",
                    json!({
                        "routineId": routine.id.clone(),
                        "title": routine.title.clone(),
                        "queued": false,
                        "missed": routine.missed_last_gap,
                        "taskId": queued_id.clone(),
                    }),
                );
                let routine_event = events.publish(
                    "",
                    "",
                    "routine",
                    json!({
                        "routineId": routine.id.clone(),
                        "title": routine.title.clone(),
                        "queued": false,
                        "missed": routine.missed_last_gap,
                    }),
                );
                let title = if routine.missed_last_gap > 0 {
                    format!(
                        "{} caught up after {} missed run{}",
                        routine.title,
                        routine.missed_last_gap,
                        if routine.missed_last_gap == 1 {
                            ""
                        } else {
                            "s"
                        }
                    )
                } else {
                    format!("{} started", routine.title)
                };
                if !routine.delivery.posts_only_results() {
                    notifications.push(
                        Notification::new(
                            "routine",
                            title,
                            routine.prompt.clone(),
                            routine.conversation_id.as_deref().unwrap_or_default(),
                            "",
                        )
                        .with_source_event(routine_event.sequence),
                    );
                }
                fired += 1;
            } else {
                guard.tasks.retain(|task| task.id != queued_id);
                tracing::warn!(routine = %routine.id, "routine could not be admitted");
            }
        }
        guard.bump();
        (guard.clone(), removed_workspaces)
    };
    if let Some(browser) = browser {
        for workspace in removed_workspaces {
            browser.release_canonical(&workspace);
        }
    }
    if let Some(store) = store {
        store::persist(store, &snapshot);
        if persist_heartbeat && let Some(path) = store.write_daily_backup(&snapshot, now) {
            tracing::info!(path = %path.display(), "wrote the daily product-state backup");
        }
    }
    // Pings held back while the owner was frustrated flush as one batched
    // note once the mood recovers or the oldest has waited long enough. The
    // batch is itself non-urgent, so a still-frustrated owner simply keeps
    // holding it through the ordinary suppression path.
    if let Some(held) = crate::affect::flush_due(now) {
        let count = held.len();
        let titles = held
            .iter()
            .map(|(_, title)| title.clone())
            .take(3)
            .collect::<Vec<_>>()
            .join("; ");
        notifications.push(Notification::new(
            "settled",
            format!(
                "{count} update{} while you were busy",
                if count == 1 { "" } else { "s" }
            ),
            titles,
            "",
            "",
        ));
    }
    for notification in notifications {
        notify::spawn_delivery(
            snapshot.notifications.clone(),
            snapshot.devices.clone(),
            notification,
        );
    }
    fired
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::worker::TurnInbox;

    fn state_with_routine(schedule: &str) -> (Arc<Mutex<ProductState>>, String, u64) {
        let mut state = ProductState::default();
        let routine = state
            .routines
            .add("Tidy notes", "tidy the notes", schedule, Some("c1".into()))
            .unwrap();
        let next = routine.next_run_at;
        (Arc::new(Mutex::new(state)), routine.id, next)
    }

    #[test]
    fn a_due_routine_becomes_a_tagged_turn() {
        let (state, routine_id, next) = state_with_routine("every:10m");
        let (turn_tx, inbox) = TurnInbox::channel();
        let events = EventBus::default();
        let fired = run_tick(&state, None, &events, &turn_tx, next + 1000, false);
        assert_eq!(fired, 1);
        let command = inbox.try_recv().expect("the routine is admitted");
        assert_eq!(command.request.text, "tidy the notes");
        assert_eq!(command.request.conversation_id.as_deref(), Some("c1"));
        assert_eq!(
            command.request.routine_id.as_deref(),
            Some(routine_id.as_str())
        );

        let guard = state.lock().unwrap();
        assert_eq!(
            guard.routines.routines[0].runs, 0,
            "the worker counts a run when the durable task exists, not the scheduler"
        );
        assert!(guard.routines.routines[0].next_run_at > next);
        assert!(guard.presence.heartbeat_at > 0);
        assert!(events.since(0).iter().any(|event| event.kind == "routine"));
    }

    #[test]
    fn a_paused_assistant_queues_routines_instead_of_running_them() {
        let (state, routine_id, next) = state_with_routine("every:10m");
        state.lock().unwrap().control.paused = true;
        let (turn_tx, inbox) = TurnInbox::channel();
        let events = EventBus::default();
        let fired = run_tick(&state, None, &events, &turn_tx, next + 1000, false);
        assert_eq!(fired, 0);
        assert!(inbox.try_recv().is_none());
        let guard = state.lock().unwrap();
        assert_eq!(guard.control.queue.len(), 1);
        assert_eq!(guard.control.queue[0].text, "tidy the notes");
        assert_eq!(
            guard.control.queue[0].routine_id.as_deref(),
            Some(routine_id.as_str()),
            "a surface can tell a queued firing from a queued message"
        );
        assert_eq!(
            guard.routines.get(&routine_id).unwrap().last_status,
            "queued"
        );
    }

    #[test]
    fn a_tick_before_the_next_run_does_nothing() {
        let (state, _, next) = state_with_routine("every:10m");
        let (turn_tx, inbox) = TurnInbox::channel();
        let events = EventBus::default();
        assert_eq!(
            run_tick(&state, None, &events, &turn_tx, next - 30_000, false),
            0
        );
        assert!(inbox.try_recv().is_none());
    }
}
