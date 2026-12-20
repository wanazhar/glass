//! The durable turn worker.
//!
//! Work waits in one queue with two lanes: a message a person typed outranks a
//! routine firing, and a firing that is held back says so through presence.
//! A dispatcher hands each command to a lane, and each lane is a runtime
//! subprocess with one durable conversation of its own, so two chats make
//! progress at the same time instead of queueing behind the first. Within one
//! chat turns stay serial, in arrival order.
//! Each command is accepted with its durable task id as soon as the runtime
//! admits it, which lets the HTTP surface answer at once and stream the rest.
//!
//! The worker is also where the assistant behaves like an always-on assistant
//! rather than a request handler: it carries remembered facts into each turn,
//! notices details worth remembering, records presence, and notifies the person
//! when a turn lands or fails.

use crate::events::EventBus;
use crate::live::LiveStore;
use crate::memory;
use crate::notify::{self, Notification};
use crate::state::{ConversationRecord, ProductState, TaskRecord, TranscriptEntry};
use crate::store::{self, StateStore};
use crate::{
    MarbleError, MarbleTurn, TurnOptions, conversation::Conversation, conversation::SteerRequest,
};
#[cfg(test)]
use glass_runtime_client::TurnInput;
use serde_json::json;
use std::collections::{HashMap, VecDeque};
use std::fmt;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Condvar, Mutex, mpsc};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

/// Build the host-tool router every worker lane shares, plus the cell that
/// carries the current turn's marble identity. The lane engine outlives any
/// one turn and serves every marble, so the router cannot trust the lane's
/// birth identity: it reads the marble from the cell, and the worker sets the
/// cell as each turn begins. Without that, a named marble's turn would resolve
/// connectors, grants, and knowledge as the default Marble.
pub fn lane_marble_router(
    root: &std::path::Path,
    desktop: Option<Arc<crate::desktop::DesktopProxy>>,
    pool: std::sync::Weak<crate::prism::PrismPool>,
) -> Result<(crate::tools::ToolRouter, Arc<Mutex<String>>), MarbleError> {
    let turn_marble = Arc::new(Mutex::new("marble".to_string()));
    let browser_headed = desktop.is_some();
    let browser_profile = {
        let pool = pool.clone();
        let turn_marble = turn_marble.clone();
        Arc::new(move || {
            let owner = turn_marble
                .lock()
                .unwrap_or_else(|error| error.into_inner())
                .clone();
            pool.upgrade()
                .map(|pool| pool.browser_profile_name(&owner))
                .unwrap_or_else(|| crate::accounts::default_profile_name(&owner))
        })
    };
    let router = crate::tools::ToolRouter::new(root)?
        .with_desktop(desktop)
        .with_browser_profile_source(browser_headed, browser_profile)
        .with_marble({
            let root = root.to_path_buf();
            let turn_marble = turn_marble.clone();
            move |scope, name, arguments| {
                let Some(pool) = pool.upgrade() else {
                    return crate::tools::ToolOutcome::error("the marble pool is gone");
                };
                let owner = turn_marble
                    .lock()
                    .unwrap_or_else(|error| error.into_inner())
                    .clone();
                pool.marble_tool(&owner, &root, scope, name, arguments)
            }
        });
    Ok((router, turn_marble))
}

/// One message waiting for the durable turn worker.
#[derive(Debug, Clone)]
pub struct TurnRequest {
    pub device_time_zone: Option<String>,
    pub client_message: Option<crate::state::ClientMessage>,
    pub thread_id: Option<String>,
    pub conversation_id: Option<String>,
    pub text: String,
    pub request_id: String,
    pub cancel: Arc<AtomicBool>,
    /// Marble identity and tool card this turn runs as. Empty means the host
    /// default Marble.
    pub marble_id: Option<String>,
    /// Set when a routine, not a person, admitted this turn.
    pub routine_id: Option<String>,
    /// Set when this firing's run was already counted while admission held it.
    /// Admitting it then records the task id without counting the run again.
    pub routine_counted: bool,
    /// Set when a person ran the routine by hand while it was disabled. The
    /// schedule is paused, but this firing was asked for, so it still runs.
    pub routine_override: bool,
    /// Set when an event trigger admitted this firing. It still counts as a
    /// routine run, but unlike a clock/manual run it does not move the schedule.
    pub routine_event: bool,
    /// Uploaded attachments included with this user message (A14).
    pub attachments: Vec<crate::attachments::AttachmentRecord>,
    /// Optional sending client render capabilities (`glass-ui` schema v1).
    pub client_render: Option<serde_json::Value>,
}

/// Durable identity of an admitted turn.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AcceptedTurn {
    pub conversation_id: String,
    pub task_id: String,
}

/// Queued turn plus the acknowledgement channel used by the HTTP surface.
pub struct TurnCommand {
    pub request: TurnRequest,
    pub accepted: mpsc::Sender<Result<AcceptedTurn, MarbleError>>,
}

/// Cancel flags for the turns the worker is actually running.
///
/// The worker owns this table because it is the only place that knows a task id
/// for every turn: a routine firing on its own clock and a queued message
/// dispatched by resuming admission are both running turns, and a person who
/// presses stop should not have to care which one it is.
#[derive(Debug, Clone, Default)]
pub struct CancelRegistry {
    flags: Arc<Mutex<HashMap<String, Arc<AtomicBool>>>>,
}

impl CancelRegistry {
    fn map(&self) -> std::sync::MutexGuard<'_, HashMap<String, Arc<AtomicBool>>> {
        self.flags.lock().unwrap_or_else(|error| error.into_inner())
    }

    pub fn register(&self, task_id: &str, flag: Arc<AtomicBool>) {
        self.map().insert(task_id.to_string(), flag);
    }

    pub fn forget(&self, task_id: &str) {
        self.map().remove(task_id);
    }

    /// Ask one running turn to stop; returns whether it was still running.
    pub fn request(&self, task_id: &str) -> bool {
        let flag = self.map().get(task_id).cloned();
        match flag {
            Some(flag) => {
                flag.store(true, Ordering::Relaxed);
                true
            }
            None => false,
        }
    }

    /// Every running turn, so one deliberate stop can cancel all of them.
    pub fn running(&self) -> Vec<(String, Arc<AtomicBool>)> {
        self.map()
            .iter()
            .map(|(task_id, flag)| (task_id.clone(), Arc::clone(flag)))
            .collect()
    }

    pub fn len(&self) -> usize {
        self.map().len()
    }

    pub fn is_empty(&self) -> bool {
        self.map().is_empty()
    }
}

/// Where a correction goes: one channel per engine lane.
///
/// A correction must reach the engine that owns the running turn, and each lane
/// drains only its own channel. The HTTP surface resolves the conversation's
/// lane from the durable document and sends there.
#[derive(Debug, Clone, Default)]
pub struct SteerSink {
    lanes: Arc<Mutex<HashMap<u8, mpsc::Sender<SteerRequest>>>>,
}

impl SteerSink {
    /// One lane, for a host that runs a single engine.
    pub fn single(sender: mpsc::Sender<SteerRequest>) -> Self {
        let sink = Self::default();
        sink.add(0, sender);
        sink
    }

    /// Register the channel one engine drains.
    pub fn add(&self, lane: u8, sender: mpsc::Sender<SteerRequest>) {
        self.lanes
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .insert(lane, sender);
    }

    /// Hand one correction to a lane; false when that lane is not serving.
    pub fn send(&self, lane: u8, request: SteerRequest) -> bool {
        self.lanes
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .get(&lane)
            .map(|sender| sender.send(request).is_ok())
            .unwrap_or(false)
    }
}

/// Which lane a waiting command belongs to.
///
/// One engine lane runs one turn at a time, so work submitted now waits for the
/// running turn to settle. What it must not do is wait behind scheduled work: a
/// routine firing can run later, while a person is standing in front of the
/// assistant. Typed messages therefore drain first, and routine firings wait.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TurnLane {
    Human,
    Routine,
}

impl TurnLane {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Human => "human",
            Self::Routine => "routine",
        }
    }
}

/// Commands waiting for the turn worker, one lane per priority.
struct Inbox {
    state: Mutex<InboxState>,
    ready: Condvar,
}

#[derive(Default)]
struct InboxState {
    human: VecDeque<TurnCommand>,
    routine: VecDeque<TurnCommand>,
    /// Live [`TurnSender`] handles; the last one leaving stops the worker.
    senders: usize,
    closed: bool,
}

fn lock_inbox(inbox: &Inbox) -> std::sync::MutexGuard<'_, InboxState> {
    inbox
        .state
        .lock()
        .unwrap_or_else(|error| error.into_inner())
}

/// Next command to run: typed messages first, then routine firings, each lane in
/// arrival order.
fn pop_next(state: &mut InboxState) -> Option<TurnCommand> {
    state
        .human
        .pop_front()
        .or_else(|| state.routine.pop_front())
}

/// The turn worker is not running, so nothing can be handed over.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TurnWorkerGone;

impl fmt::Display for TurnWorkerGone {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str("the turn worker is not running")
    }
}

impl std::error::Error for TurnWorkerGone {}

/// Hand a command to the turn worker.
///
/// Every clone keeps the worker alive, so dropping the last surface stops it
/// once its current turn settles.
type LaneQueues = Arc<Mutex<Vec<(Arc<Inbox>, Arc<AtomicUsize>)>>>;

pub struct TurnSender {
    inbox: Arc<Inbox>,
    live: bool,
    lanes: LaneQueues,
}

impl TurnSender {
    /// A sender with no worker behind it, for a surface that never dispatches.
    pub fn detached() -> Self {
        Self {
            inbox: Arc::new(Inbox {
                state: Mutex::new(InboxState::default()),
                ready: Condvar::new(),
            }),
            live: false,
            lanes: Arc::default(),
        }
    }

    /// Queue one command; the answer is its place among the commands waiting in
    /// front of it in the same lane.
    pub fn send(&self, command: TurnCommand) -> Result<usize, TurnWorkerGone> {
        self.send_owned(command).map_err(|_| TurnWorkerGone)
    }

    fn send_owned(&self, command: TurnCommand) -> Result<usize, Box<TurnCommand>> {
        if !self.live {
            return Err(Box::new(command));
        }
        let lane = command.request.lane();
        let mut state = lock_inbox(&self.inbox);
        if state.senders == 0 || state.closed {
            return Err(Box::new(command));
        }
        let position = match lane {
            TurnLane::Human => {
                state.human.push_back(command);
                state.human.len()
            }
            TurnLane::Routine => {
                state.routine.push_back(command);
                state.routine.len()
            }
        };
        drop(state);
        self.inbox.ready.notify_one();
        Ok(position)
    }

    pub(crate) fn remove_queued(&self, task_id: &str) {
        fn remove(inbox: &Inbox, task_id: &str) -> usize {
            let mut state = lock_inbox(inbox);
            let before = state.human.len() + state.routine.len();
            state
                .human
                .retain(|command| command.request.host_task_id() != task_id);
            state
                .routine
                .retain(|command| command.request.host_task_id() != task_id);
            before - state.human.len() - state.routine.len()
        }
        remove(&self.inbox, task_id);
        for (inbox, in_flight) in self
            .lanes
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .iter()
        {
            in_flight.fetch_sub(remove(inbox, task_id), Ordering::Relaxed);
        }
    }

    /// Commands handed over that the worker has not started yet.
    pub fn waiting(&self) -> usize {
        self.waiting_in(TurnLane::Human) + self.waiting_in(TurnLane::Routine)
    }

    /// Commands waiting in one lane.
    pub fn waiting_in(&self, lane: TurnLane) -> usize {
        let state = lock_inbox(&self.inbox);
        match lane {
            TurnLane::Human => state.human.len(),
            TurnLane::Routine => state.routine.len(),
        }
    }
}

impl fmt::Debug for TurnSender {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("TurnSender")
            .field("live", &self.live)
            .field("waiting", &self.waiting())
            .finish()
    }
}

impl Clone for TurnSender {
    fn clone(&self) -> Self {
        if self.live {
            let mut state = lock_inbox(&self.inbox);
            state.senders = state.senders.saturating_add(1);
        }
        Self {
            inbox: Arc::clone(&self.inbox),
            live: self.live,
            lanes: self.lanes.clone(),
        }
    }
}

impl Drop for TurnSender {
    fn drop(&mut self) {
        if !self.live {
            return;
        }
        let last = {
            let mut state = lock_inbox(&self.inbox);
            state.senders = state.senders.saturating_sub(1);
            state.senders == 0
        };
        if last {
            // Nothing can send any more, so a waiting worker wakes up and stops.
            self.inbox.ready.notify_all();
        }
    }
}

/// The worker side of the turn queue.
pub struct TurnInbox {
    inbox: Arc<Inbox>,
}

impl Drop for TurnInbox {
    fn drop(&mut self) {
        lock_inbox(&self.inbox).closed = true;
    }
}

impl TurnInbox {
    /// A sender for every surface, and the worker's own receiving handle.
    pub fn channel() -> (TurnSender, Self) {
        let inbox = Arc::new(Inbox {
            state: Mutex::new(InboxState {
                human: VecDeque::new(),
                routine: VecDeque::new(),
                senders: 1,
                closed: false,
            }),
            ready: Condvar::new(),
        });
        (
            TurnSender {
                inbox: Arc::clone(&inbox),
                live: true,
                lanes: Arc::default(),
            },
            Self { inbox },
        )
    }

    /// Block until a command is waiting. `None` once every sender is gone.
    pub fn recv(&self) -> Option<TurnCommand> {
        let mut state = lock_inbox(&self.inbox);
        loop {
            if let Some(command) = pop_next(&mut state) {
                return Some(command);
            }
            if state.senders == 0 {
                return None;
            }
            state = self
                .inbox
                .ready
                .wait(state)
                .unwrap_or_else(|error| error.into_inner());
        }
    }

    /// Wait at most `timeout` for a command.
    pub fn recv_timeout(&self, timeout: Duration) -> Option<TurnCommand> {
        let state = lock_inbox(&self.inbox);
        let (mut state, _) = self
            .inbox
            .ready
            .wait_timeout_while(state, timeout, |state| {
                state.human.is_empty() && state.routine.is_empty() && state.senders > 0
            })
            .unwrap_or_else(|error| error.into_inner());
        pop_next(&mut state)
    }

    /// Take a command if one is already waiting.
    pub fn try_recv(&self) -> Option<TurnCommand> {
        pop_next(&mut lock_inbox(&self.inbox))
    }

    /// Commands waiting across both lanes.
    pub fn waiting(&self) -> usize {
        let state = lock_inbox(&self.inbox);
        state.human.len() + state.routine.len()
    }
}

impl fmt::Debug for TurnInbox {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("TurnInbox")
            .field("waiting", &self.waiting())
            .finish()
    }
}

/// Current unix time in milliseconds.
pub fn now_millis() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|elapsed| elapsed.as_millis() as u64)
        .unwrap_or_default()
}

fn truncate(text: &str, limit: usize) -> String {
    let trimmed = text.trim();
    if trimmed.chars().count() <= limit {
        return trimmed.to_string();
    }
    let mut title: String = trimmed.chars().take(limit).collect();
    title.push('…');
    title
}

fn lock(state: &Mutex<ProductState>) -> std::sync::MutexGuard<'_, ProductState> {
    state.lock().unwrap_or_else(|error| error.into_inner())
}

/// Builds the engine session one lane runs on.
pub type LaneFactory = Arc<dyn Fn(u8) -> Result<Conversation, MarbleError> + Send + Sync>;

/// A pool of engine lanes and the channel that feeds them.
pub struct TurnPool {
    pub sender: TurnSender,
    pub steer: SteerSink,
}

/// One lane's runtime handle, as the dispatcher sees it.
struct LaneRuntime {
    sender: TurnSender,
    /// Commands handed to this lane that have not settled yet, including the
    /// one it is running. The dispatcher sends new chats to the lightest lane.
    in_flight: Arc<AtomicUsize>,
}

/// One lane's queue, created before its engine so work can be handed over while
/// that engine is still starting.
struct LaneQueue {
    sender: TurnSender,
    receiver: TurnInbox,
    steer_tx: mpsc::Sender<SteerRequest>,
    steer_rx: mpsc::Receiver<SteerRequest>,
    in_flight: Arc<AtomicUsize>,
}

/// What a lane thread needs besides its own engine session.
struct LaneParts {
    state: Arc<Mutex<ProductState>>,
    store: Option<Arc<StateStore>>,
    live: LiveStore,
    events: EventBus,
    cancels: CancelRegistry,
}

/// Start a pool of durable turn lanes.
///
/// This is the only turn loop: a host with one engine passes one lane, and the
/// dispatcher simply sends every command to it. Lane zero starts immediately, so
/// an engine that cannot launch still fails at startup. Other lanes start on
/// first use: a host that never opens a second chat pays nothing for the
/// capacity.
#[allow(clippy::too_many_arguments)]
pub fn spawn_turn_pool(
    lanes: usize,
    factory: LaneFactory,
    state: Arc<Mutex<ProductState>>,
    store: Option<Arc<StateStore>>,
    live: LiveStore,
    events: EventBus,
    cancels: CancelRegistry,
) -> Result<TurnPool, MarbleError> {
    events.attach_replies(&mut lock(&state));
    let lanes = lanes.max(1);
    let (sender, inbox) = TurnInbox::channel();
    let steer = SteerSink::default();
    let wiring = LaneWiring {
        queues: sender.lanes.clone(),
        factory,
        state: Arc::clone(&state),
        store,
        live,
        events,
        cancels,
        steer: steer.clone(),
    };
    let mut runtimes: Vec<Option<LaneRuntime>> = (0..lanes).map(|_| None).collect();
    runtimes[0] = Some(wiring.start(0)?);
    let spawned = std::thread::Builder::new()
        .name("glass-marble-turns".into())
        .spawn(move || {
            let mut next = 1;
            while let Some(mut command) = inbox.recv() {
                {
                    let mut state = lock(&wiring.state);
                    if state.everyone_pending.contains_key(&command.request.host_task_id()) {
                        let id = crate::everyone::session_id(
                            crate::everyone::DEFAULT_SPEAKER,
                            command.request.thread_id.as_deref(),
                        );
                        crate::everyone::ensure_session(&mut state, &id);
                        command.request.conversation_id = Some(id);
                    }
                }
                let lane = choose_lane(
                    &wiring.state,
                    command.request.conversation_id.as_deref(),
                    &runtimes,
                    &mut next,
                );
                if runtimes[lane].is_none() {
                    // Starting an engine launches a subprocess and greets it,
                    // which can take seconds. Doing that here would hold up
                    // every other chat, so the lane starts on its own thread and
                    // its queue takes the message now.
                    match wiring.spawn(lane as u8) {
                        Ok(runtime) => runtimes[lane] = Some(runtime),
                        Err(error) => {
                            undelivered(
                                &wiring.state,
                                wiring.store.as_deref(),
                                &wiring.events,
                                command,
                                error,
                            );
                            continue;
                        }
                    }
                }
                if let Some(command) = hand_over(&mut runtimes, lane, command) {
                    undelivered(
                        &wiring.state,
                        wiring.store.as_deref(),
                        &wiring.events,
                        command,
                        MarbleError::Protocol(
                            "the engine that would run this message stopped before it started, so the message was not delivered; send it again"
                                .into(),
                        ),
                    );
                }
            }
            // Dropping the lane senders ends every lane loop, which shuts its
            // engine down once the current turn has settled.
            drop(runtimes);
        });
    if let Err(error) = spawned {
        tracing::error!(%error, "could not start the marble turn dispatcher");
        return Err(MarbleError::Io(error));
    }
    Ok(TurnPool { sender, steer })
}

/// What every lane thread needs besides its own engine session.
struct LaneWiring {
    queues: LaneQueues,
    factory: LaneFactory,
    state: Arc<Mutex<ProductState>>,
    store: Option<Arc<StateStore>>,
    live: LiveStore,
    events: EventBus,
    cancels: CancelRegistry,
    steer: SteerSink,
}

impl LaneWiring {
    /// The queue one lane drains, ready before its engine is.
    fn queue(&self) -> LaneQueue {
        let (sender, receiver) = TurnInbox::channel();
        let (steer_tx, steer_rx) = mpsc::channel();
        let in_flight = Arc::new(AtomicUsize::new(0));
        self.queues
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .push((sender.inbox.clone(), in_flight.clone()));
        LaneQueue {
            sender,
            receiver,
            steer_tx,
            steer_rx,
            in_flight,
        }
    }

    /// Handles a lane thread needs besides its own engine.
    fn parts(&self) -> LaneParts {
        LaneParts {
            state: Arc::clone(&self.state),
            store: self.store.clone(),
            live: self.live.clone(),
            events: self.events.clone(),
            cancels: self.cancels.clone(),
        }
    }

    /// Start one lane's engine and the thread that drains its queue, waiting for
    /// the engine to answer.
    ///
    /// Lane zero starts this way, so a host whose engine cannot launch fails at
    /// startup instead of on the first message.
    fn start(&self, index: u8) -> Result<LaneRuntime, MarbleError> {
        let LaneQueue {
            sender,
            receiver,
            steer_tx,
            steer_rx,
            in_flight,
        } = self.queue();
        let conversation = (self.factory)(index)?.with_steering(steer_rx);
        self.steer.add(index, steer_tx);
        let runtime = LaneRuntime {
            sender: sender.clone(),
            in_flight: Arc::clone(&in_flight),
        };
        let parts = self.parts();
        std::thread::Builder::new()
            .name(format!("glass-marble-turn-{index}"))
            .spawn(move || drain(index, receiver, in_flight, conversation, parts))
            .map_err(MarbleError::Io)?;
        Ok(runtime)
    }

    /// Start one lane's engine off the calling thread.
    ///
    /// The queue exists at once, so the dispatcher hands over work and moves on
    /// while this engine launches. A lane whose engine cannot start keeps
    /// answering every message it is handed with that failure: nothing waits
    /// behind an engine that will never run.
    fn spawn(&self, index: u8) -> Result<LaneRuntime, MarbleError> {
        let LaneQueue {
            sender,
            receiver,
            steer_tx,
            steer_rx,
            in_flight,
        } = self.queue();
        let runtime = LaneRuntime {
            sender: sender.clone(),
            in_flight: Arc::clone(&in_flight),
        };
        drop(sender);
        let factory = Arc::clone(&self.factory);
        let steer = self.steer.clone();
        let parts = self.parts();
        std::thread::Builder::new()
            .name(format!("glass-marble-turn-{index}"))
            .spawn(move || {
                let conversation = match (factory)(index) {
                    Ok(conversation) => conversation.with_steering(steer_rx),
                    Err(error) => {
                        // This engine never came up, so this lane can never run
                        // a turn. Answer every message it is handed, now and
                        // later, instead of leaving them in a queue nothing
                        // drains.
                        let reason = error.to_string();
                        while let Some(command) = receiver.recv() {
                            in_flight.fetch_sub(1, Ordering::Relaxed);
                            undelivered(
                                &parts.state,
                                parts.store.as_deref(),
                                &parts.events,
                                command,
                                MarbleError::Protocol(reason.clone()),
                            );
                        }
                        return;
                    }
                };
                steer.add(index, steer_tx);
                drain(index, receiver, in_flight, conversation, parts);
            })
            .map_err(MarbleError::Io)?;
        Ok(runtime)
    }
}

/// Hand one command to a lane, taking a dead lane out of service.
///
/// A dead lane must not swallow the message: the command comes back so the
/// caller can be told it will not run, and the lane is retired so later chats
/// are not handed to it.
fn hand_over(
    runtimes: &mut [Option<LaneRuntime>],
    lane: usize,
    command: TurnCommand,
) -> Option<TurnCommand> {
    let Some(runtime) = runtimes[lane].as_ref() else {
        return Some(command);
    };
    runtime.in_flight.fetch_add(1, Ordering::Relaxed);
    match runtime.sender.send_owned(command) {
        Ok(_) => None,
        Err(command) => {
            Arc::clone(&runtime.in_flight).fetch_sub(1, Ordering::Relaxed);
            runtimes[lane] = None;
            Some(*command)
        }
    }
}

/// Publish the derived contract row for one built-in lane.
fn publish_worker(state: &Arc<Mutex<ProductState>>, events: &EventBus, marble_id: &str) {
    let worker_id = format!("worker-{marble_id}");
    let worker = {
        let guard = lock(state);
        guard
            .worker_documents()
            .into_iter()
            .find(|worker| worker["id"].as_str() == Some(worker_id.as_str()))
    };
    if let Some(worker) = worker {
        events.publish("", "", "worker.updated", json!({"worker": worker}));
    }
}

/// Publish one contract task row after the durable ledger changed.
fn publish_task(state: &Arc<Mutex<ProductState>>, events: &EventBus, task_id: &str, kind: &str) {
    let payload = {
        let guard = lock(state);
        guard
            .tasks
            .iter()
            .find(|task| task.id == task_id)
            .map(|task| (task.conversation_id.clone(), guard.task_document(task)))
    };
    if let Some((conversation_id, task)) = payload {
        events.publish(&conversation_id, task_id, kind, json!({"task": task}));
    }
}

/// Answer work that will never run.
///
/// The surface may already have answered `202 queued` and stopped listening —
/// admission gives up long before an engine can finish starting — so the durable
/// row and the event stream carry the failure too. A message that cannot run
/// must not sit in the document looking like it is still waiting its turn.
fn undelivered(
    state: &Arc<Mutex<ProductState>>,
    store: Option<&StateStore>,
    events: &EventBus,
    command: TurnCommand,
    error: MarbleError,
) {
    let TurnCommand { request, accepted } = command;
    let queued_id = request.host_task_id();
    let conversation_id = request
        .conversation_id
        .clone()
        .unwrap_or_else(|| format!("recovered-{queued_id}"));
    let message = error.to_string();
    let snapshot = {
        let mut guard = lock(state);
        if guard
            .tasks
            .iter()
            .any(|task| task.id == queued_id && task.status == "cancelled")
        {
            return;
        }
        guard.upsert_task(TaskRecord {
            id: queued_id.clone(),
            conversation_id: conversation_id.clone(),
            status: "failed".into(),
            owner: "agent".into(),
            prompt: request.text.clone(),
            at: now_millis(),
            marble_id: String::new(),
            routine_id: request.routine_id.clone().unwrap_or_default(),
        });
        guard.bind_thread(&queued_id, request.thread_id.as_deref());
        guard.conversation_mut(&conversation_id);
        if let Some(task) = guard.tasks.iter_mut().find(|t| t.id == queued_id) {
            task.conversation_id = conversation_id.clone();
        }
        guard.record_failure(&conversation_id, &queued_id, &message);
        crate::everyone::claim(&mut guard, &queued_id, &queued_id);
        crate::everyone::mirror_settlement(&mut guard, &queued_id, "", "failed", &[]);
        guard.bump();
        guard.clone()
    };
    store::persist_optional(store, &snapshot);
    publish_task(state, events, &queued_id, "task.created");
    publish_task(state, events, &queued_id, "task.settled");
    // Whoever is still waiting for admission hears the failure; a surface that
    // already answered `202` learns it from the row and the stream.
    let _ = accepted.send(Err(error));
    events.publish(
        &conversation_id,
        &queued_id,
        "error",
        json!({"message": crate::failure::MESSAGE, "failure":crate::failure::FailureInfo::of(&message), "revision": snapshot.revision}),
    );
}

/// Drain one lane's queue until the last sender is gone.
fn drain(
    lane: u8,
    receiver: TurnInbox,
    in_flight: Arc<AtomicUsize>,
    mut conversation: Conversation,
    parts: LaneParts,
) {
    loop {
        let Some(command) = receiver.recv_timeout(Duration::from_secs(1)) else {
            if lock_inbox(&receiver.inbox).senders == 0 {
                break;
            }
            conversation.check_idle_transport(&parts.state);
            let completion = lock(&parts.state).take_job_completion(lane);
            if let Some(completion) = completion {
                let mut request =
                    TurnRequest::new(Some(completion.conversation_id), completion.prompt);
                request.marble_id = completion.marble_id;
                let (accepted, _answer) = mpsc::channel();
                in_flight.fetch_add(1, Ordering::Relaxed);
                run_command(
                    TurnCommand { request, accepted },
                    lane,
                    &mut conversation,
                    &parts.state,
                    parts.store.as_deref(),
                    &parts.live,
                    &parts.events,
                    &parts.cancels,
                );
                in_flight.fetch_sub(1, Ordering::Relaxed);
            }
            continue;
        };
        run_command(
            command,
            lane,
            &mut conversation,
            &parts.state,
            parts.store.as_deref(),
            &parts.live,
            &parts.events,
            &parts.cancels,
        );
        in_flight.fetch_sub(1, Ordering::Relaxed);
    }
    let _ = conversation.shutdown();
}

/// Which lane takes the next command.
///
/// A conversation belongs to the engine that created its session, so its lane
/// is recorded on the conversation and reused. New chats go to the lane with
/// the fewest turns ahead, and ties rotate so two fresh chats do not land on
/// the same engine.
fn choose_lane(
    state: &Mutex<ProductState>,
    conversation_id: Option<&str>,
    runtimes: &[Option<LaneRuntime>],
    next: &mut usize,
) -> usize {
    if runtimes.is_empty() {
        return 0;
    }
    let mut state = lock(state);
    let record = conversation_id.and_then(|id| {
        state
            .conversations
            .iter_mut()
            .find(|record| record.id == id)
    });
    if let Some(record) = &record
        && record.lane != ConversationRecord::UNASSIGNED_LANE
    {
        return usize::from(record.lane).min(runtimes.len() - 1);
    }
    let mut best = *next % runtimes.len();
    let mut best_load = usize::MAX;
    for offset in 0..runtimes.len() {
        let index = (*next + offset) % runtimes.len();
        let load = runtimes[index]
            .as_ref()
            .map(|runtime| runtime.in_flight.load(Ordering::Relaxed))
            .unwrap_or(0);
        if load < best_load {
            best = index;
            best_load = load;
        }
    }
    *next = (best + 1) % runtimes.len();
    if let Some(record) = record {
        // Reserve the lane before dispatch so queued first sends share it.
        record.lane = best as u8;
    }
    best
}

/// Whether a routine firing is still wanted at the moment it is admitted.
///
/// A firing can wait behind typed messages, behind another turn, or in the pause
/// queue, and the routine may be removed or disabled meanwhile. A removed
/// routine always drops its firing; a disabled one only does so unless a person
/// ran it by hand, which overrides the pause.
fn firing_still_wanted(
    state: &Mutex<ProductState>,
    routine_id: &str,
    override_pause: bool,
) -> bool {
    let guard = lock(state);
    guard.routines.get(routine_id).is_some_and(|routine| {
        (routine.enabled || override_pause)
            && (routine.marble_id == "marble" || guard.prism.get(&routine.marble_id).is_some())
    })
}

/// Run the nightly consolidation firing as deterministic host work.
///
/// The dream is maintenance, not a conversation: no model turn is admitted, no
/// engine is needed, and nothing a model might say can become a rule. The task
/// keeps the exact lifecycle of any other routine run — queued, running,
/// settled — so presence, the task list, and the routine row all tell the
/// truth about what the night did. The digest lands in the chat only when the
/// night changed something worth reading over coffee.
fn run_dream_firing(
    request: TurnRequest,
    sender: Option<mpsc::Sender<Result<AcceptedTurn, MarbleError>>>,
    state: &Arc<Mutex<ProductState>>,
    store: Option<&StateStore>,
    events: &EventBus,
) {
    let queued_id = request.host_task_id();
    let now = now_millis();
    // The journal read is file IO, so it happens before the state lock: a slow
    // disk must never stall every other turn behind consolidation.
    let executions = crate::dream::read_tool_executions();
    let mut sender = sender;
    let (snapshot, report, conversation_id, marble_id) = {
        let mut guard = lock(state);
        let routine_id = crate::dream::DREAM_ROUTINE_ID;
        if request.routine_counted {
            // The firing was counted when admission held it, so record which
            // task carries it instead of counting the run again.
            guard.routines.note_admitted(routine_id, &queued_id);
        } else if request.routine_event {
            guard.routines.note_event_run(routine_id, &queued_id, now);
        } else {
            guard.routines.note_run(routine_id, &queued_id, now);
        }
        let report = crate::dream::consolidate(&mut guard, &executions, now);
        let conversation_id = crate::dream::dream_conversation(&guard)
            .or_else(|| request.conversation_id.clone())
            .unwrap_or_default();
        let marble_id = guard
            .routines
            .get(routine_id)
            .map(|routine| routine.marble_id.clone())
            .unwrap_or_else(|| "marble".into());
        if !conversation_id.is_empty() {
            let record = guard.conversation_mut(&conversation_id);
            record.updated_at = now;
            if !record.task_ids.iter().any(|id| id == &queued_id) {
                record.task_ids.push(queued_id.clone());
            }
        }
        guard.set_task_status(&queued_id, "completed");
        guard.routines.note_settled(
            &queued_id,
            if report.substantive() {
                "completed"
            } else {
                "silent"
            },
        );
        // The digest is the one batched place the owner reads what the night
        // learned. Quiet nights post nothing: the digest object still
        // refreshes for the review route, but nobody is nagged over nothing.
        if report.substantive() && !report.digest_text.is_empty() && !conversation_id.is_empty() {
            guard.push_transcript(TranscriptEntry {
                conversation_id: conversation_id.clone(),
                kind: "assistant".into(),
                text: report.digest_text.clone(),
                task_id: queued_id.clone(),
                at: now,
                ..Default::default()
            });
        }
        guard.presence.mark_settled();
        guard.bump();
        (guard.clone(), report, conversation_id, marble_id)
    };
    store::persist_optional(store, &snapshot);
    events.publish(
        &conversation_id,
        &queued_id,
        "state",
        json!({"revision": snapshot.revision, "status": "completed"}),
    );
    publish_task(state, events, &queued_id, "task.settled");
    publish_worker(state, events, &marble_id);
    events.publish(
        &conversation_id,
        &queued_id,
        "routine.settled",
        json!({
            "routineId": crate::dream::DREAM_ROUTINE_ID,
            "taskId": queued_id,
            "status": if report.substantive() { "completed" } else { "silent" },
            "posted": report.substantive() && !report.digest_text.is_empty(),
        }),
    );
    events.publish(
        &conversation_id,
        &queued_id,
        "learning.digest",
        json!({
            "generatedAt": now,
            "substantive": report.substantive(),
            "merged": report.duplicates_merged,
            "decayed": report.decayed,
            "promoted": report.promoted,
            "procedures": report.procedures_drafted,
            "toolTips": report.tool_tips_drafted,
            "corrections": report.corrections_canonicalized,
            "proposalsWaiting": report.proposals_waiting,
        }),
    );
    if report.substantive() && !report.digest_text.is_empty() && !conversation_id.is_empty() {
        if let Some(entry) = snapshot
            .transcript
            .iter()
            .rev()
            .find(|entry| entry.task_id == queued_id && entry.kind == "assistant")
        {
            events.publish(
                &conversation_id,
                &queued_id,
                "entry",
                serde_json::to_value(entry).unwrap_or(json!(null)),
            );
        }
        let title = snapshot
            .conversations
            .iter()
            .find(|record| record.id == conversation_id)
            .map(|record| record.title.clone())
            .unwrap_or_else(|| "Marble".into());
        // The notification belongs to the morning like the digest itself:
        // quiet hours hold it inside the window it was written in.
        notify::spawn_delivery(
            snapshot.notifications.clone(),
            snapshot.devices.clone(),
            Notification::new(
                "settled",
                title,
                report.digest_text.chars().take(220).collect::<String>(),
                &conversation_id,
                &queued_id,
            ),
        );
    }
    if let Some(sender) = sender.take() {
        let _ = sender.send(Ok(AcceptedTurn {
            conversation_id,
            task_id: queued_id,
        }));
    }
}

#[allow(clippy::too_many_arguments)]
fn run_command(
    command: TurnCommand,
    lane: u8,
    conversation: &mut Conversation,
    state: &Arc<Mutex<ProductState>>,
    store: Option<&StateStore>,
    live: &LiveStore,
    events: &EventBus,
    cancels: &CancelRegistry,
) {
    let TurnCommand { request, accepted } = command;
    conversation.set_store(store);
    let mut sender = Some(accepted);
    // The surface records a queued placeholder before handing the message over,
    // so a `202 queued` is visible in the document. The real task replaces it as
    // soon as the engine issues an id, and it is removed if the turn never
    // starts at all.
    let queued_id = request.host_task_id();
    {
        let mut guard = lock(state);
        if guard
            .tasks
            .iter()
            .any(|task| task.id == queued_id && task.status == "cancelled")
        {
            return;
        }
        guard.set_task_status(&queued_id, "running");
    }
    publish_task(state, events, &queued_id, "task.updated");
    // A firing waits in the routine lane, and the routine can be removed or
    // disabled while it waits. Running it then would be work nobody asked for
    // any more, so drop the placeholder and say why instead of starting a turn.
    if let Some(routine_id) = request.routine_id.clone()
        && !firing_still_wanted(state, &routine_id, request.routine_override)
    {
        let snapshot = {
            let mut guard = lock(state);
            guard.tasks.retain(|task| task.id != queued_id);
            guard.bump();
            guard.clone()
        };
        store::persist_optional(store, &snapshot);
        events.publish(
            "",
            "",
            "routine",
            json!({
                "routineId": routine_id,
                "skipped": true,
                "reason": "the routine was removed or disabled while its firing waited",
            }),
        );
        return;
    }
    // The nightly consolidation is deterministic host work, not a model turn:
    // it intercepts here, before the engine is even asked to wake, so the
    // dream runs the same whether the runtime is healthy, busy, or down.
    if request.routine_id.as_deref() == Some(crate::dream::DREAM_ROUTINE_ID) {
        run_dream_firing(request, sender.take(), state, store, events);
        return;
    }
    // A turn cannot start on an engine that stopped answering. Replacing it
    // here, before the durable task exists, means the person gets either a real
    // answer or a clear failure — never a turn that was silently lost.
    match conversation.ensure_runtime() {
        Ok(false) => {}
        Ok(true) => {
            let (snapshot, restarts) = {
                let mut guard = lock(state);
                guard
                    .presence
                    .runtime
                    .note_engine_restart(conversation.engine_id());
                guard.bump();
                let restarts = guard.presence.runtime.restarts;
                (guard.clone(), restarts)
            };
            store::persist_optional(store, &snapshot);
            events.publish(
                "",
                "",
                "runtime",
                json!({"restarted": true, "restarts": restarts, "revision": snapshot.revision}),
            );
        }
        Err(error) => {
            {
                let mut guard = lock(state);
                guard
                    .presence
                    .runtime
                    .note_engine_failure(conversation.engine_id(), error.to_string());
                guard.tasks.retain(|task| task.id != queued_id);
                guard.bump();
            }
            events.publish(
                "",
                "",
                "runtime",
                json!({"restarted": false, "error": error.to_string()}),
            );
            if let Some(sender) = sender.take() {
                let _ = sender.send(Err(error));
            }
            return;
        }
    }
    let prompt = request.text.clone();
    // Journal the turn while it runs: the durable document only learns about the
    // reply when the turn settles, so a crash in between used to lose every word
    // a person had already watched arrive.
    let mut live_turn = live.begin(
        &prompt,
        "Marble",
        request.conversation_id.as_deref().unwrap_or_default(),
        &request.request_id,
    );
    // A model chosen from a surface applies to conversations created from now
    // on; Core keeps an existing session on the model it started with.
    let agent = {
        let guard = lock(state);
        let agent = request
            .marble_id
            .as_deref()
            .filter(|id| *id != "marble")
            .and_then(|id| guard.prism.get(id).cloned())
            .unwrap_or_else(|| guard.prism.default_marble());
        conversation
            .set_model((!guard.model.trim().is_empty()).then(|| guard.model.trim().to_owned()));
        conversation.set_card_model(agent.model(""));
        let roster = guard
            .prism
            .marbles
            .iter()
            .filter(|other| other.id != agent.id)
            .map(|other| other.name.clone())
            .collect();
        conversation.set_roster(roster, agent.id == "lead");
        conversation.set_read_only_posture(!guard.control.profile.allows_writes());
        agent
    };
    conversation.set_turn_marble(&agent.id);
    conversation.set_knowledge_owner(&agent.id);
    conversation.set_agent_tools(agent.card.as_ref().map(|card| card.tools.clone()));
    if let Some(card) = agent.card.as_ref() {
        conversation.set_session_limits(card.max_tokens, card.reasoning_budget, card.image_input);
    } else {
        conversation.set_session_limits(None, None, Some(true));
    }
    if let Some(reason) = {
        let guard = lock(state);
        crate::usage::daily_limit_error(&guard, &agent.id, now_millis())
    } {
        let conversation_id = request
            .conversation_id
            .clone()
            .unwrap_or_else(|| format!("refused-{queued_id}"));
        let snapshot = {
            let mut guard = lock(state);
            guard.conversation_mut(&conversation_id);
            guard.set_task_status(&queued_id, "failed");
            guard.record_failure(&conversation_id, &queued_id, &reason);
            crate::everyone::mirror_settlement(&mut guard, &queued_id, "", "failed", &[]);
            guard.bump();
            guard.clone()
        };
        store::persist_optional(store, &snapshot);
        publish_task(state, events, &queued_id, "task.settled");
        events.publish(
            &conversation_id,
            &queued_id,
            "error",
            json!({"message": crate::failure::MESSAGE, "failure":crate::failure::FailureInfo::of(&reason), "revision": snapshot.revision}),
        );
        if let Some(sender) = sender.take() {
            let _ = sender.send(Err(MarbleError::Protocol(reason)));
        }
        return;
    }
    let routine = request
        .routine_id
        .as_deref()
        .and_then(|id| lock(state).routines.get(id).cloned());
    let routine_posts_only_results = routine
        .as_ref()
        .is_some_and(|routine| routine.delivery.posts_only_results());
    let conversation_id = request.conversation_id.clone();
    let mut turn = MarbleTurn {
        conversation_id: conversation_id.clone(),
        device_time_zone: request.device_time_zone.clone(),
        request_id: request.request_id.clone(),
        task_id: Some(request.host_task_id()),
        input: crate::normalize::engine_input(
            &lock(state),
            conversation_id.as_deref(),
            &agent.id,
            &prompt,
            Some(&request.host_task_id()),
        ),
    };
    if routine_posts_only_results {
        turn.input
            .context
            .push(glass_runtime_client::protocol::ContextBlock::Text {
                text: crate::routine::no_result_instruction(),
            });
    }
    if !request.attachments.is_empty()
        && let Some(data_dir) = store.as_ref().and_then(|s| s.data_dir())
    {
        let allow_images = agent
            .card
            .as_ref()
            .and_then(|card| card.image_input)
            .unwrap_or(true);
        let turn_workspace = store
            .as_ref()
            .and_then(|s| {
                let conv_id = turn.conversation_id.as_deref()?;
                let ws_scope = crate::everyone::group_session_thread(conv_id).unwrap_or(conv_id);
                s.conversation_root(ws_scope).map(|r| r.join("workspace"))
            })
            .unwrap_or_else(|| conversation.cwd().to_path_buf());
        let att_store =
            crate::attachments::AttachmentStore::new(data_dir.to_path_buf(), Some(turn_workspace));
        let (images, ctx_blocks, note) =
            att_store.project_for_turn(&request.attachments, allow_images);
        turn.input.images.extend(images);
        turn.input.context.extend(ctx_blocks);
        if let Some(note) = note {
            turn.input.text = format!("{note}\n\n{}", turn.input.text);
        }
    }
    if let Some(render_note) = request
        .client_render
        .as_ref()
        .and_then(crate::normalize::client_render_context)
    {
        turn.input
            .context
            .push(glass_runtime_client::protocol::ContextBlock::Text { text: render_note });
    }
    if let Some(context) = request
        .thread_id
        .as_deref()
        .and_then(|id| lock(state).thread_preamble(id))
    {
        turn.input.text = format!("{context}\n\n{}", turn.input.text);
    }
    let mut accepted_turn: Option<AcceptedTurn> = None;
    let routine_id = request.routine_id.clone();
    let cancel = Arc::clone(&request.cancel);
    let mut on_accepted = |conversation_id: &str, task_id: &str| {
        let identity = AcceptedTurn {
            conversation_id: conversation_id.to_string(),
            task_id: task_id.to_string(),
        };
        if let Some(previous) = accepted_turn.replace(identity.clone()) {
            cancels.forget(&previous.task_id);
        }
        // The worker registers the flag, so every admitted turn is cancellable —
        // including one a routine fired or one a resume dispatched.
        cancels.register(task_id, Arc::clone(&cancel));
        let snapshot = {
            let mut guard = lock(state);
            guard.presence.mark_turn();
            guard.bump();
            let now = now_millis();
            let title = truncate(&prompt, 64);
            let record = guard.conversation_mut(conversation_id);
            // The lane owns this session, so a later turn or a correction comes
            // back to the same engine instead of a second one that has never
            // heard of this conversation.
            record.lane = lane;
            if record.marble_id.is_none()
                && !crate::everyone::is_session(conversation_id)
                && conversation_id != crate::everyone::EVERYONE_CONVERSATION
                && conversation_id != crate::threads::GROUP_CONVERSATION
            {
                record.marble_id = Some(agent.id.clone());
            }
            if record.title.is_empty() {
                record.title = title;
            }
            record.updated_at = now;
            if !record.task_ids.iter().any(|id| id == task_id) {
                record.task_ids.push(task_id.to_string());
            }
            guard.tasks.retain(|task| task.id != queued_id);
            guard.bind_thread(task_id, request.thread_id.as_deref());
            crate::everyone::claim(&mut guard, &queued_id, task_id);
            guard.upsert_task(TaskRecord {
                // The default assistant's rows keep the canonical empty owner
                // string every other reader understands; only roster marbles
                // stamp their id.
                marble_id: if agent.id == "marble" {
                    String::new()
                } else {
                    agent.id.clone()
                },
                id: task_id.to_string(),
                conversation_id: conversation_id.to_string(),
                status: "running".into(),
                owner: "agent".into(),
                prompt: prompt.clone(),
                at: now,
                routine_id: routine_id.clone().unwrap_or_default(),
            });
            if !routine_posts_only_results {
                guard.push_transcript(TranscriptEntry {
                    id: request
                        .client_message
                        .as_ref()
                        .map(|message| message.entry_id.clone())
                        .unwrap_or_default(),
                    client_message_id: request
                        .client_message
                        .as_ref()
                        .map(|message| message.id.clone()),
                    conversation_id: conversation_id.to_string(),
                    kind: "user".into(),
                    text: prompt.clone(),
                    task_id: task_id.to_string(),
                    at: now,
                    attachments: request.attachments.clone(),
                    ..Default::default()
                });
            }
            if let Some(routine_id) = &routine_id {
                if request.routine_counted {
                    // The firing was counted when admission held it, so record
                    // which task carries it instead of counting it twice.
                    guard.routines.note_admitted(routine_id, task_id);
                } else if request.routine_event {
                    guard.routines.note_event_run(routine_id, task_id, now);
                } else {
                    guard.routines.note_run(routine_id, task_id, now);
                }
            }
            guard.memory.note_use(&agent.id);
            guard.learning.note_applied(&agent.id, &prompt, now);
            guard.clone()
        };
        store::persist_optional(store, &snapshot);
        publish_task(state, events, task_id, "task.updated");
        publish_worker(state, events, &agent.id);
        // The conversation is durable with its lane before the caller is told
        // it exists, so the very next turn or correction is routed to the
        // engine that owns the session instead of guessing lane zero.
        if let Some(sender) = sender.take() {
            let _ = sender.send(Ok(identity));
        }
        if let Some(client) = &request.client_message
            && let Some(entry) = snapshot
                .transcript
                .iter()
                .find(|entry| entry.id == client.entry_id)
        {
            events.publish(
                conversation_id,
                task_id,
                "entry",
                serde_json::to_value(entry).unwrap(),
            );
        }
        events.publish(
            conversation_id,
            task_id,
            "state",
            json!({"revision": snapshot.revision, "status": "running"}),
        );
    };
    let result = crate::run_turn(
        &turn,
        conversation,
        TurnOptions {
            group: false,
            cancel: Some(request.cancel.as_ref()),
            round_cancel: None,
            on_accepted: Some(&mut on_accepted),
            live: live_turn.as_mut(),
            max_turn_tokens: agent.card.as_ref().map(|card| card.max_tokens_per_turn),
        },
    );
    match result {
        Ok(reply) => {
            cancels.forget(&reply.task_id);
            let routine_sentinel = routine_posts_only_results
                && !reply.cancelled
                && reply.text.trim() == crate::routine::NO_RESULT_SENTINEL;
            let (snapshot, suggestion, memory_surface, suppress_routine_result) = {
                let mut guard = lock(state);
                guard.presence.mark_settled();
                guard.presence.runtime.note_ok();
                guard.bump();
                let now = now_millis();
                let status = if reply.cancelled {
                    "cancelled"
                } else {
                    "completed"
                };
                guard.set_task_status(&reply.task_id, status);
                guard.conversation_mut(&reply.conversation_id).updated_at = now;
                let attachments = guard
                    .reply_attachments
                    .remove(&reply.task_id)
                    .unwrap_or_default();
                // A sentinel is an instruction, not a deliverable. If the model
                // attached output anyway, that output is substantive and must
                // not disappear just because the text happened to match.
                let suppress_routine_result = routine_sentinel && attachments.is_empty();
                if !suppress_routine_result && !reply.reasoning.trim().is_empty() {
                    guard.push_transcript(TranscriptEntry {
                        conversation_id: reply.conversation_id.clone(),
                        kind: "reasoning".into(),
                        text: reply.reasoning.clone(),
                        task_id: reply.task_id.clone(),
                        at: now,
                        ..Default::default()
                    });
                }
                if !suppress_routine_result
                    && (!reply.text.trim().is_empty() || !attachments.is_empty())
                {
                    guard.push_transcript(TranscriptEntry {
                        conversation_id: reply.conversation_id.clone(),
                        kind: "assistant".into(),
                        text: reply.text.clone(),
                        task_id: reply.task_id.clone(),
                        at: now,
                        attachments: attachments.clone(),
                        ..Default::default()
                    });
                }
                guard.routines.note_settled(
                    &reply.task_id,
                    if suppress_routine_result {
                        "silent"
                    } else {
                        status
                    },
                );
                crate::everyone::mirror_settlement(
                    &mut guard,
                    &reply.task_id,
                    &reply.text,
                    status,
                    &attachments,
                );
                guard.settle_knowledge(&reply, &agent.id, &prompt);
                let surface = guard.action_surface(&reply.conversation_id, &reply.task_id);
                // A durable detail is offered, never memorized silently.
                let suggestion = (!suppress_routine_result)
                    .then(|| memory::detect(&prompt))
                    .flatten()
                    .and_then(|(text, kind, reason)| {
                        guard
                            .memory
                            .suggest_on_surface(&text, &kind, &reason, &surface)
                            .map(|suggestion| (suggestion, kind))
                    });
                (guard.clone(), suggestion, surface, suppress_routine_result)
            };
            store::persist_optional(store, &snapshot);
            let state_event = events.publish(
                &reply.conversation_id,
                &reply.task_id,
                "state",
                json!({
                    "revision": snapshot.revision,
                    "status": if reply.cancelled { "cancelled" } else { "completed" },
                }),
            );
            publish_task(state, events, &reply.task_id, "task.settled");
            publish_worker(state, events, &agent.id);
            if let Some(routine_id) = routine_id.as_deref() {
                events.publish(
                    &reply.conversation_id,
                    &reply.task_id,
                    "routine.settled",
                    json!({
                        "routineId": routine_id,
                        "taskId": reply.task_id,
                        "status": if suppress_routine_result { "silent" } else if reply.cancelled { "cancelled" } else { "completed" },
                        "posted": !suppress_routine_result && !reply.cancelled,
                    }),
                );
            }
            if let Some((suggestion, kind)) = suggestion {
                let memory_event = events.publish(
                    &memory_surface.conversation_id,
                    &reply.task_id,
                    "memory_suggestion",
                    json!({
                        "suggestionId": suggestion.id,
                        "text": suggestion.text,
                        "kind": kind,
                        "conversationId": memory_surface.conversation_id.clone(),
                        "threadId": memory_surface.thread_id.clone(),
                        "agentId": memory_surface.agent_id.clone(),
                        "agentName": memory_surface.agent_name.clone(),
                    }),
                );
                notify::spawn_delivery(
                    snapshot.notifications.clone(),
                    snapshot.devices.clone(),
                    Notification::new(
                        "memory",
                        "Remember this?",
                        format!("Marble can remember: {}", suggestion.text),
                        &memory_surface.conversation_id,
                        &reply.task_id,
                    )
                    .with_source_event(memory_event.sequence),
                );
            }
            if !reply.cancelled && !suppress_routine_result {
                let title = snapshot
                    .conversations
                    .iter()
                    .find(|record| record.id == reply.conversation_id)
                    .map(|record| record.title.clone())
                    .unwrap_or_else(|| "Marble".into());
                notify::spawn_delivery(
                    snapshot.notifications.clone(),
                    snapshot.devices.clone(),
                    Notification::new(
                        "settled",
                        title,
                        reply.preview(220),
                        &reply.conversation_id,
                        &reply.task_id,
                    )
                    .with_source_event(state_event.sequence),
                );
            }
        }
        Err(error) => {
            if conversation.transport_failed() {
                lock(state)
                    .presence
                    .runtime
                    .note_engine_failure(conversation.engine_id(), error.to_string());
            }
            if let Some(sender) = sender.take() {
                // The turn never started, so the queued placeholder must not
                // outlive it and look like work that is still waiting.
                let snapshot = {
                    let mut guard = lock(state);
                    let conversation_id = request
                        .conversation_id
                        .clone()
                        .unwrap_or_else(|| format!("recovered-{queued_id}"));
                    guard.upsert_task(TaskRecord {
                        id: queued_id.clone(),
                        conversation_id: conversation_id.clone(),
                        status: "failed".into(),
                        owner: "agent".into(),
                        prompt: request.text.clone(),
                        at: now_millis(),
                        marble_id: String::new(),
                        routine_id: request.routine_id.clone().unwrap_or_default(),
                    });
                    guard.conversation_mut(&conversation_id);
                    if let Some(task) = guard.tasks.iter_mut().find(|t| t.id == queued_id) {
                        task.conversation_id = conversation_id.clone();
                    }
                    guard.bind_thread(&queued_id, request.thread_id.as_deref());
                    if let Some(routine_id) = request.routine_id.as_deref() {
                        if request.routine_counted {
                            guard.routines.note_admitted(routine_id, &queued_id);
                        } else if request.routine_event {
                            guard
                                .routines
                                .note_event_run(routine_id, &queued_id, now_millis());
                        } else {
                            guard
                                .routines
                                .note_run(routine_id, &queued_id, now_millis());
                        }
                        guard.routines.note_settled(&queued_id, "failed");
                    }
                    guard.record_failure(&conversation_id, &queued_id, &error.to_string());
                    crate::everyone::claim(&mut guard, &queued_id, &queued_id);
                    crate::everyone::mirror_settlement(&mut guard, &queued_id, "", "failed", &[]);
                    guard.bump();
                    guard.clone()
                };
                store::persist_optional(store, &snapshot);
                publish_task(state, events, &queued_id, "task.created");
                publish_task(state, events, &queued_id, "task.settled");
                if let Some(routine_id) = request.routine_id.as_deref() {
                    let event_conversation = request
                        .conversation_id
                        .clone()
                        .unwrap_or_else(|| format!("recovered-{queued_id}"));
                    events.publish(
                        &event_conversation,
                        &queued_id,
                        "routine.settled",
                        json!({
                            "routineId": routine_id,
                            "taskId": queued_id,
                            "status": "failed",
                            "posted": true,
                        }),
                    );
                }
                let _ = sender.send(Err(error));
                return;
            }
            if let Some(identity) = &accepted_turn {
                cancels.forget(&identity.task_id);
                let snapshot = {
                    let mut guard = lock(state);
                    guard.presence.mark_settled();
                    guard.bump();
                    guard.set_task_status(&identity.task_id, "failed");
                    guard.routines.note_settled(&identity.task_id, "failed");
                    guard.record_failure(
                        &identity.conversation_id,
                        &identity.task_id,
                        &error.to_string(),
                    );
                    crate::everyone::mirror_settlement(
                        &mut guard,
                        &identity.task_id,
                        "",
                        "failed",
                        &[],
                    );
                    guard.clone()
                };
                store::persist_optional(store, &snapshot);
                publish_task(state, events, &identity.task_id, "task.settled");
                publish_worker(state, events, &agent.id);
                let error_event = events.publish(
                    &identity.conversation_id,
                    &identity.task_id,
                    "error",
                    json!({"message": crate::failure::MESSAGE, "failure":crate::failure::FailureInfo::of(&error.to_string()), "revision": snapshot.revision}),
                );
                if let Some(routine_id) = request.routine_id.as_deref() {
                    events.publish(
                        &identity.conversation_id,
                        &identity.task_id,
                        "routine.settled",
                        json!({
                            "routineId": routine_id,
                            "taskId": identity.task_id,
                            "status": "failed",
                            "posted": true,
                        }),
                    );
                }
                notify::spawn_delivery(
                    snapshot.notifications.clone(),
                    snapshot.devices.clone(),
                    Notification::new(
                        "failed",
                        "Marble hit a problem",
                        crate::failure::MESSAGE,
                        &identity.conversation_id,
                        &identity.task_id,
                    )
                    .with_source_event(error_event.sequence),
                );
            } else {
                events.publish(
                    "",
                    &request.host_task_id(),
                    "error",
                    json!({ "message": crate::failure::MESSAGE }),
                );
            }
        }
    }
}

/// Carry remembered facts into the turn as context, so memory is used rather
/// than merely stored.
#[cfg(test)]
fn turn_input(state: &Arc<Mutex<ProductState>>, text: &str) -> TurnInput {
    crate::normalize::engine_input(&lock(state), None, "marble", text, None)
}

/// Convenience constructor for one inbound message.
impl TurnRequest {
    pub fn new(conversation_id: Option<String>, text: impl Into<String>) -> Self {
        Self {
            device_time_zone: None,
            client_message: None,
            thread_id: None,
            conversation_id,
            text: text.into(),
            request_id: crate::next_request_id(),
            cancel: Arc::new(AtomicBool::new(false)),
            marble_id: None,
            routine_id: None,
            routine_counted: false,
            routine_override: false,
            routine_event: false,
            attachments: Vec::new(),
            client_render: None,
        }
    }

    /// Stable product task id for this queued turn, available before the
    /// engine admits it. Queued, running, settled, routine and API rows all
    /// use this one id instead of a temporary `queued-*` placeholder.
    pub fn host_task_id(&self) -> String {
        format!("task-{}", self.request_id)
    }

    /// A routine firing whose run was already counted while admission held it.
    /// Resuming a paused queue hands it back in the routine lane, and admission
    /// attaches its task id so settlement still reaches the routine.
    pub fn counted_routine(mut self, routine_id: impl Into<String>) -> Self {
        self.routine_id = Some(routine_id.into());
        self.routine_counted = true;
        self
    }

    /// A turn a person typed outranks one a schedule fired.
    pub fn lane(&self) -> TurnLane {
        if self.routine_id.is_some() {
            TurnLane::Routine
        } else {
            TurnLane::Human
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lane_browser_profile_tracks_the_turn_marble() {
        let root = std::env::temp_dir().join(format!(
            "marble-lane-browser-profile-{}",
            crate::next_request_id()
        ));
        std::fs::create_dir_all(&root).unwrap();
        let (router, turn_marble) =
            lane_marble_router(&root, None, std::sync::Weak::new()).unwrap();

        assert_eq!(
            router.browser_options().profile,
            Some(crate::accounts::default_profile_name("marble"))
        );
        *turn_marble.lock().unwrap() = "atlas".to_string();
        assert_eq!(
            router.browser_options().profile,
            Some(crate::accounts::default_profile_name("atlas"))
        );
        assert!(!router.browser_options().headed);

        let _ = std::fs::remove_dir_all(root);
    }

    #[cfg(unix)]
    #[test]
    fn lane_browser_calls_use_the_turn_marble_profile() {
        use std::os::unix::fs::PermissionsExt;

        let root = std::env::temp_dir().join(format!(
            "marble-lane-browser-spawn-{}",
            crate::next_request_id()
        ));
        std::fs::create_dir_all(&root).unwrap();
        let binary = root.join("glass-browser");
        let calls = root.join("browser-args.log");
        let script = format!(
            r#"#!/usr/bin/env python3
import json, sys
calls_path = {calls:?}
with open(calls_path, "a") as output:
    output.write(" ".join(sys.argv[1:]) + "\n")
for line in sys.stdin:
    request = json.loads(line)
    method = request.get("method")
    if method == "notifications/initialized":
        continue
    if method == "initialize":
        result = {{"protocolVersion":"2024-11-05","capabilities":{{}},"serverInfo":{{"name":"fake","version":"1"}}}}
    elif method == "glass/browserEndpoint":
        result = {{"port":47123,"attached":False}}
    elif method == "glass/control/registerLane":
        params = request["params"]
        result = {{"registered":True,"released":True,"laneId":params["laneId"],"rootTargetId":params["rootTargetId"]}}
    elif method == "glass/control/unregisterLane":
        result = {{"unregistered":True,"laneId":request["params"]["laneId"],"closedTargets":1}}
    elif method == "glass/control/targetState":
        params = request["params"]
        result = {{"laneId":params["laneId"],"targetId":params["targetId"],"state":"released"}}
    elif method == "tools/list":
        result = {{"tools":[
            {{"name":"browser_snapshot","description":"Snapshot.","inputSchema":{{"type":"object","properties":{{}}}}}},
            {{"name":"browser_tabs","description":"Tabs.","inputSchema":{{"type":"object","properties":{{}}}}}}
        ]}}
    elif method == "tools/call":
        name = request["params"]["name"]
        if name == "browser_tabs":
            action = request["params"]["arguments"]["action"]
            if action == "new":
                payload = {{"id":"target-main-1","url":"about:blank","title":"","active":False}}
            elif action == "list":
                payload = []
            else:
                payload = {{"ok":True}}
            result = {{"content":[{{"type":"text","text":json.dumps(payload)}}]}}
        else:
            result = {{"content":[{{"type":"text","text":"{{\"url\":\"https://example.test\"}}"}}]}}
    else:
        continue
    print(json.dumps({{"jsonrpc":"2.0","id":request["id"],"result":result}}), flush=True)
"#,
            calls = calls.to_string_lossy()
        );
        std::fs::write(&binary, script).unwrap();
        std::fs::set_permissions(&binary, std::fs::Permissions::from_mode(0o755)).unwrap();

        let (router, turn_marble) =
            lane_marble_router(&root, None, std::sync::Weak::new()).unwrap();
        *turn_marble.lock().unwrap() = "atlas".to_string();
        let router =
            router.with_browser(Arc::new(crate::browser::BrowserPool::new(binary).unwrap()));
        let outcome = router.execute("glass.browser.snapshot", &json!({}));
        assert!(!outcome.is_error, "the fake browser snapshot failed");

        let profile = crate::accounts::default_profile_name("atlas");
        let args = std::fs::read_to_string(&calls).unwrap();
        let profile_spawn = args
            .lines()
            .find(|line| line.contains(&format!("--profile {profile}")))
            .unwrap_or_else(|| panic!("no browser child used {profile}: {args:?}"));
        assert!(!profile_spawn.contains("--incognito"));
        assert!(profile_spawn.contains("--target-control-only"));
        let attached_spawn = args
            .lines()
            .find(|line| line.contains("--attach"))
            .unwrap_or_else(|| panic!("no lane browser attached to the shared owner: {args:?}"));
        assert!(attached_spawn.contains("--target-id target-main-1"));
        assert!(attached_spawn.contains("--isolate-target"));
        assert!(!attached_spawn.contains("--profile"));
        let _ = std::fs::remove_dir_all(root);
    }

    fn lane_with(load: usize) -> Option<LaneRuntime> {
        let (sender, _receiver) = TurnInbox::channel();
        Some(LaneRuntime {
            sender,
            in_flight: Arc::new(AtomicUsize::new(load)),
        })
    }

    #[test]
    fn cancellation_removes_commands_from_a_lane_queue() {
        let (sender, _) = TurnInbox::channel();
        let (lane, receiver) = TurnInbox::channel();
        let in_flight = Arc::new(AtomicUsize::new(1));
        sender
            .lanes
            .lock()
            .unwrap()
            .push((lane.inbox.clone(), in_flight.clone()));
        let request = TurnRequest::new(None, "never run");
        let id = request.host_task_id();
        lane.send(TurnCommand {
            request,
            accepted: mpsc::channel().0,
        })
        .unwrap();
        sender.remove_queued(&id);
        assert!(receiver.try_recv().is_none());
        assert_eq!(in_flight.load(Ordering::Relaxed), 0);
    }

    #[test]
    fn a_bound_conversation_returns_to_its_lane_and_new_work_spreads() {
        let state = Mutex::new(ProductState::default());
        {
            let mut guard = state.lock().unwrap();
            guard.conversation_mut("c-2").lane = 2;
            guard.conversation_mut("empty").lane = ConversationRecord::UNASSIGNED_LANE;
            guard.bump();
        }
        let runtimes = vec![lane_with(0), lane_with(0), lane_with(0)];
        let mut next = 0;
        assert_eq!(choose_lane(&state, Some("c-2"), &runtimes, &mut next), 2);

        // New chats take the lightest lane, and ties rotate so two fresh chats
        // do not land on one engine.
        let busy = vec![lane_with(1), lane_with(0), lane_with(0)];
        let mut next = 0;
        assert_eq!(choose_lane(&state, None, &busy, &mut next), 1);
        assert_eq!(choose_lane(&state, None, &busy, &mut next), 2);

        // An unknown id is not allowed to strand a message: it still lands on a
        // real lane instead of failing the admission.
        let mut next = 0;
        assert_eq!(choose_lane(&state, Some("unknown"), &busy, &mut next), 1);
        next = 0;
        assert_eq!(choose_lane(&state, Some("empty"), &busy, &mut next), 1);
        assert_eq!(choose_lane(&state, Some("empty"), &busy, &mut next), 1);
    }

    #[test]
    fn a_lane_whose_thread_stopped_hands_the_command_back() {
        let (sender, receiver) = TurnInbox::channel();
        // The lane's thread is gone, so its queue can never reach an engine.
        drop(receiver);
        let mut runtimes = vec![Some(LaneRuntime {
            sender,
            in_flight: Arc::new(AtomicUsize::new(0)),
        })];
        let command = TurnCommand {
            request: TurnRequest::new(None, "still here"),
            accepted: mpsc::channel().0,
        };
        let returned = hand_over(&mut runtimes, 0, command)
            .expect("a dead lane returns the command instead of swallowing it");
        assert_eq!(returned.request.text, "still here");
        assert!(
            runtimes[0].is_none(),
            "the dead lane is taken out of service"
        );
    }

    #[test]
    fn a_firing_for_a_removed_or_disabled_routine_is_not_wanted() {
        let state = Arc::new(Mutex::new(ProductState::default()));
        let routine_id = {
            let mut guard = lock(&state);
            guard
                .routines
                .add("Sweep", "sweep the notes", "every:1h", None)
                .expect("a routine")
                .id
        };
        assert!(firing_still_wanted(&state, &routine_id, false));

        lock(&state).routines.set_enabled(&routine_id, false);
        assert!(
            !firing_still_wanted(&state, &routine_id, false),
            "a disabled routine's waiting firing is skipped"
        );
        assert!(
            firing_still_wanted(&state, &routine_id, true),
            "but a firing a person ran by hand overrides the pause"
        );

        lock(&state).routines.remove(&routine_id);
        assert!(
            !firing_still_wanted(&state, &routine_id, true),
            "a removed routine's waiting firing is skipped, override or not"
        );
    }

    #[test]
    fn typed_messages_drain_before_routine_firings() {
        let (sender, inbox) = TurnInbox::channel();
        let routine = |text: &str| {
            let mut request = TurnRequest::new(None, text);
            request.routine_id = Some("routine-1".into());
            TurnCommand {
                request,
                accepted: mpsc::channel().0,
            }
        };
        assert_eq!(sender.send(routine("sweep")).expect("queued"), 1);
        assert_eq!(sender.send(routine("tidy")).expect("queued"), 2);
        let typed = TurnCommand {
            request: TurnRequest::new(None, "typed now"),
            accepted: mpsc::channel().0,
        };
        assert_eq!(
            sender.send(typed).expect("queued"),
            1,
            "a typed message counts only typed messages in front of it"
        );
        assert_eq!(sender.waiting(), 3);
        assert_eq!(sender.waiting_in(TurnLane::Routine), 2);

        let first = inbox.try_recv().expect("the typed message is next");
        assert_eq!(first.request.text, "typed now");
        assert_eq!(first.request.lane(), TurnLane::Human);
        let second = inbox.try_recv().expect("then the first firing");
        assert_eq!(second.request.text, "sweep");
        assert_eq!(second.request.lane(), TurnLane::Routine);
        assert_eq!(
            inbox
                .try_recv()
                .expect("then the second firing")
                .request
                .text,
            "tidy"
        );
        assert!(inbox.try_recv().is_none());

        drop(sender);
        assert!(
            inbox.recv().is_none(),
            "the worker stops when the last surface is gone"
        );
    }

    #[test]
    fn the_cancel_table_covers_every_running_turn() {
        let cancels = CancelRegistry::default();
        let flag = Arc::new(AtomicBool::new(false));
        cancels.register("task-1", Arc::clone(&flag));
        assert_eq!(cancels.running().len(), 1);
        assert!(cancels.request("task-1"));
        assert!(flag.load(Ordering::Relaxed));
        assert!(!cancels.request("task-2"));
        cancels.forget("task-1");
        assert!(!cancels.request("task-1"));
    }

    #[test]
    fn titles_are_bounded_and_trimmed() {
        assert_eq!(truncate("  hello  ", 10), "hello");
        assert_eq!(truncate("abcdefghij", 4), "abcd…");
    }

    #[test]
    fn request_ids_are_unique_per_message() {
        let first = TurnRequest::new(None, "a");
        let second = TurnRequest::new(None, "a");
        assert_ne!(first.request_id, second.request_id);
        assert!(first.routine_id.is_none());
    }

    #[test]
    fn remembered_facts_are_carried_into_the_turn() {
        let mut product = ProductState::default();
        let plain = turn_input(&Arc::new(Mutex::new(product.clone())), "hello");
        assert!(plain.context.is_empty());
        assert!(plain.text.contains("Current date and time:"));
        product
            .memory
            .remember("my name is Azhar", "role", "c1", true, "")
            .unwrap();
        let instructions = product
            .memory
            .turn_instructions("marble", None, false, "hello");
        assert!(instructions.contains("my name is Azhar"));
        let with_memory = turn_input(&Arc::new(Mutex::new(product)), "hello");
        assert!(with_memory.context.is_empty());
        assert!(with_memory.text.ends_with("[User message]\nhello"));
        assert!(!with_memory.text.contains("my name is Azhar"));
    }
}
